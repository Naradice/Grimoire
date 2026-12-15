import { createMockEl } from '@test/helpers/mockElement';
import { Notice } from 'obsidian';

import { ConversationController } from '@/features/chat/controllers/ConversationController';
import { InboxDeliverer } from '@/features/chat/inbox/deliverInboxAnswer';
import { bindTabToConversation } from '@/features/chat/tabs/bindTabToConversation';
import { TabManager } from '@/features/chat/tabs/TabManager';
import {
  type ClosedTabSnapshot,
  type PersistedTabManagerState,
  type TabManagerCallbacks,
} from '@/features/chat/tabs/types';
import { DEFAULT_CODEX_PRIMARY_MODEL } from '@/providers/codex/types/models';

// Mock Tab module functions
const mockCreateTab = jest.fn();
const mockDestroyTab = jest.fn().mockResolvedValue(undefined);
const mockActivateTab = jest.fn();
const mockDeactivateTab = jest.fn();
const mockInitializeTabUI = jest.fn();
const mockInitializeTabControllers = jest.fn();
const mockInitializeTabService = jest.fn().mockResolvedValue(undefined);
const mockSetupServiceCallbacks = jest.fn();
const mockWireTabInputEvents = jest.fn();
const mockGetTabTitle = jest.fn().mockReturnValue('Test Tab');
const mockGetTabSettingsSnapshot = jest.fn().mockImplementation((tab: any) => tab.draftSettings ?? {});
const mockGetProviderSettingsSnapshot = jest.fn().mockImplementation(() => ({}));

jest.mock('@/features/chat/tabs/Tab', () => ({
  createTab: (...args: any[]) => mockCreateTab(...args),
  destroyTab: (...args: any[]) => mockDestroyTab(...args),
  activateTab: (...args: any[]) => mockActivateTab(...args),
  deactivateTab: (...args: any[]) => mockDeactivateTab(...args),
  initializeTabUI: (...args: any[]) => mockInitializeTabUI(...args),
  initializeTabControllers: (...args: any[]) => mockInitializeTabControllers(...args),
  initializeTabService: (...args: any[]) => mockInitializeTabService(...args),
  setupServiceCallbacks: (...args: any[]) => mockSetupServiceCallbacks(...args),
  wireTabInputEvents: (...args: any[]) => mockWireTabInputEvents(...args),
  getTabTitle: (...args: any[]) => mockGetTabTitle(...args),
  getTabSettingsSnapshot: (...args: any[]) => mockGetTabSettingsSnapshot(...args),
  refreshRuntimeContextUI: jest.fn(),
}));

const mockChooseForkTarget = jest.fn();
jest.mock('@/shared/modals/ForkTargetModal', () => ({
  chooseForkTarget: (...args: any[]) => mockChooseForkTarget(...args),
}));

const mockGetCapabilities = jest.fn().mockReturnValue({
  providerId: 'claude',
  supportsPersistentRuntime: true,
  supportsNativeHistory: true,
  supportsPlanMode: true,
  supportsRewind: true,
  supportsFork: true,
  supportsProviderCommands: true,
  supportsImageAttachments: true,
  supportsInstructionMode: true,
  supportsMcpTools: true,
  reasoningControl: 'effort',
});
const mockCommandCatalogs: Record<string, any> = {};
const mockRuntimeCommandLoaders: Record<string, any> = {};
const mockTabWarmupPolicies: Record<string, any> = {};

/**
 * Model routing, which left the registry with the chat-UI row.
 *
 * Doubled as a module rather than reached through the real one: routing reads
 * `providerCatalog().declarations(id).chatUI.models.ownsModel` now, and the
 * catalog double above answers only the two questions these suites have an
 * opinion about. Every export is given an answer, for the reason that double
 * states: a stub carrying only the member the suite happened to need throws for
 * the next caller rather than answering it.
 */
jest.mock('@/core/providers/modelRouting', () => {
  const forModel = (model: string) => (
    model.startsWith('opencode:') ? 'opencode'
      : model.startsWith('gpt-') || /^o\d/.test(model) ? 'codex' : 'claude'
  );
  return {
    getCustomModelIds: () => new Set<string>(),
    getEnabledProviderForModel: forModel,
    getProviderForModel: forModel,
    resolveProviderForModel: forModel,
    resolveSettingsProviderId: () => 'claude',
    resolveTitleGenerationProviderId: () => 'claude',
  };
});

jest.mock('@/core/providers/ProviderCatalog', () => ({
  providerCatalog: () => ({
    capabilities: (...args: any[]) => mockGetCapabilities(...args),
    // Answered rather than absent: a tab whose provider is on the projection
    // path asks the catalog for its module on creation, and a double that has
    // only the method the suite happened to need throws for every provider
    // added to that list. `undefined` is a real answer here — it means this
    // suite is not exercising the projection path — while a missing method is
    // a suite that breaks on a switch it has no opinion about.
    get: (providerId: string) => mockCatalogModules[providerId],
    // Read for the tab warm-up mode, which is a declaration on the catalog now
    // rather than a workspace service. These suites set it per case.
    declarations: (providerId: string) => ({
      warmup: mockWarmupModes[providerId] ?? 'none',
      // Read for the composer's command dropdown, which is a declaration now
      // rather than a method on the workspace catalog — so a suite that stubs
      // a catalog must say the provider has a dropdown as well.
      commandDropdown: mockCommandDropdowns[providerId],
      // The fork's provider state is a declaration now, not a registered
      // history service. The real one is a provider's own; this double is the
      // shape every module contributes.
      conversationState: {
        forkState: (sessionId: string, resumeAt: string) => ({
          forkSource: { sessionId, resumeAt },
        }),
        isPendingFork: () => false,
        resolveSessionId: (conversation: { sessionId?: string | null } | null) => (
          conversation?.sessionId ?? null
        ),
      },
    }),
  }),
}));

/**
 * What each provider warms before a turn.
 *
 * A declaration on the catalog rather than a registered workspace service:
 * every provider that had a policy returned a constant and read none of the
 * context it was handed. OpenCode warms its command discovery; everything else
 * here stays cold, which is what these cases already assumed.
 */
const mockWarmupModes: Record<string, 'none' | 'commands' | 'runtime'> = {
  opencode: 'commands',
};

/**
 * Modules the catalog answers `get` with. Empty unless a suite exercises the
 * projection path: `undefined` keeps a tab off it, which is what most cases here
 * assume.
 */
const mockCatalogModules: Record<string, unknown> = {};

/** The providers these suites open a command dropdown for. */
const mockCommandDropdowns: Record<string, {
  triggerChars: string[];
  builtInPrefix: string;
  skillPrefix: string;
  commandPrefix: string;
} | undefined> = {
  claude: { triggerChars: ['/'], builtInPrefix: '/', skillPrefix: '/', commandPrefix: '/' },
  codex: { triggerChars: ['/', '$'], builtInPrefix: '/', skillPrefix: '$', commandPrefix: '/' },
  opencode: { triggerChars: ['/'], builtInPrefix: '/', skillPrefix: '/', commandPrefix: '/' },
};

/**
 * Installs a provider's workspace services, as the workspace manager would.
 *
 * **A function rather than a module mock.** This mocked
 * `ProviderWorkspaceRegistry`, which is deleted: a provider's services live on
 * the composition root, and the plugin double below answers out of these maps.
 * What the mock was really providing was this setter.
 */
function installWorkspaceServices(providerId: string, services: any): void {
  if (services?.commandCatalog) {
    mockCommandCatalogs[providerId] = services.commandCatalog;
  } else {
    delete mockCommandCatalogs[providerId];
  }
  if (services?.runtimeCommandLoader) {
    mockRuntimeCommandLoaders[providerId] = services.runtimeCommandLoader;
  } else {
    delete mockRuntimeCommandLoaders[providerId];
  }
  if (services?.tabWarmupPolicy) {
    mockTabWarmupPolicies[providerId] = services.tabWarmupPolicy;
  } else {
    delete mockTabWarmupPolicies[providerId];
  }
}

jest.mock('@/core/providers/ProviderSettingsCoordinator', () => ({
  ProviderSettingsCoordinator: {
    getProviderSettingsSnapshot: (...args: any[]) => mockGetProviderSettingsSnapshot(...args),
  },
}));

function createMockPlugin(overrides: Record<string, any> = {}): any {
  return {
    app: {
      workspace: {
        setActiveLeaf: jest.fn(),
        revealLeaf: jest.fn(),
      },
    },
    settings: {
      maxTabs: 5,
      ...(overrides.settings || {}),
    },
    getConversationById: jest.fn().mockResolvedValue(null),
    getConversationSync: jest.fn().mockReturnValue(null),
    getConversationList: jest.fn().mockReturnValue([]),
    findConversationAcrossViews: jest.fn().mockReturnValue(null),
    // No other chat view: a restore here leaves nothing out.
    getAllViews: jest.fn().mockReturnValue([]),
    // The command catalog is a workspace port now, not a registry lookup. These
    // suites still register their catalogs through the workspace-registry
    // double above, so the workspace answers from the same map — which keeps
    // `setRuntimeCommands` and the entries the dropdown lists on one object.
    getApplicationRuntimeOrNull: () => ({
      workspaceFor: async (providerId: string) => ({
        commands: mockCommandCatalogs[providerId] ?? undefined,
        // The runtime-command row reaches the slot now rather than a registry
        // accessor, and answers from the same map for the same reason.
        runtimeCommands: mockRuntimeCommandLoaders[providerId]
          ? {
            isAvailable: (settings: unknown) => (
              mockRuntimeCommandLoaders[providerId].isAvailable(settings)
            ),
            loadCommands: (context: unknown) => (
              mockRuntimeCommandLoaders[providerId].loadCommands(context)
            ),
          }
          : undefined,
      }),
    }),
    ...overrides,
  };
}

function createMockMcpManager(): any {
  return {};
}

function createMockView(): any {
  return {
    leaf: { id: 'leaf-1' },
    getTabManager: jest.fn().mockReturnValue(null),
  };
}

/**
 * Drains the fire-and-forget priming these cases wait on.
 *
 * Six, not four: the command catalog is reached by building the provider's
 * workspace now, which is one more await than the registry lookup it replaces,
 * and a count tuned to the old path reports the priming as never having
 * happened rather than as not yet finished.
 */
async function flushMicrotasks(count = 6): Promise<void> {
  for (let i = 0; i < count; i++) {
    await Promise.resolve();
  }
}

/**
 * Waits for the call rather than for a fixed number of ticks.
 *
 * These asserted after `flushMicrotasks(6)`, which is a guess about how many
 * awaits the path takes — and it stopped being right the moment the runtime
 * command row started reaching its provider through
 * `ApplicationRuntime.workspaceFor`, which is one promise deeper than the
 * registry accessor it replaced. A count that has to be re-guessed after every
 * refactor is not a wait.
 */
async function waitForCall(mock: jest.Mock, label: string): Promise<void> {
  for (let attempt = 0; attempt < 50; attempt += 1) {
    if (mock.mock.calls.length > 0) {
      return;
    }
    await Promise.resolve();
  }
  throw new Error(`Timed out waiting for ${label}.`);
}

function createMockTabData(overrides: Record<string, any> = {}): any {
  const defaultState = {
    isStreaming: false,
    hasPendingConversationSave: false,
    needsAttention: false,
    messages: [],
    currentConversationId: null,
  };

  const defaultControllers = {
    conversationController: {
      save: jest.fn().mockResolvedValue(undefined),
      switchTo: jest.fn().mockResolvedValue(undefined),
      initializeWelcome: jest.fn(),
      refreshSessionRestartNotice: jest.fn(),
    },
    inputController: {
      handleApprovalRequest: jest.fn(),
    },
  };

  // Extract state and controllers from overrides to merge properly
  const { state: stateOverrides, controllers: controllersOverrides, ...restOverrides } = overrides;

  return {
    id: `tab-${Date.now()}-${Math.random().toString(36).substring(2, 9)}`,
    providerId: 'claude',
    conversationId: null,
    service: null,
    serviceInitialized: false,
    state: {
      ...defaultState,
      ...(stateOverrides || {}),
    },
    controllers: {
      ...defaultControllers,
      ...(controllersOverrides || {}),
    },
    dom: {
      contentEl: createMockEl(),
      inputEl: { value: '' },
    },
    ui: {
      externalContextSelector: null,
      slashCommandDropdown: null,
    },
    ...restOverrides,
  };
}

function createManager(options: {
  plugin?: any;
  callbacks?: TabManagerCallbacks;
  tabFactory?: (counter: number) => any;
} = {}): TabManager {
  jest.clearAllMocks();
  let tabCounter = 0;
  const factory = options.tabFactory ?? ((n: number) => createMockTabData({ id: `tab-${n}` }));
  mockCreateTab.mockImplementation(() => {
    tabCounter++;
    return factory(tabCounter);
  });

  return new TabManager(
    options.plugin ?? createMockPlugin(),
    createMockMcpManager(),
    createMockEl(),
    createMockView(),
    options.callbacks
  );
}

beforeEach(() => {
  mockWarmupModes.opencode = 'commands';
  for (const providerId of Object.keys(mockCatalogModules)) {
    delete mockCatalogModules[providerId];
  }
  for (const providerId of Object.keys(mockCommandCatalogs)) {
    delete mockCommandCatalogs[providerId];
  }
  for (const providerId of Object.keys(mockRuntimeCommandLoaders)) {
    delete mockRuntimeCommandLoaders[providerId];
  }
  for (const providerId of Object.keys(mockTabWarmupPolicies)) {
    delete mockTabWarmupPolicies[providerId];
  }
});

describe('TabManager - Tab Lifecycle', () => {
  let callbacks: TabManagerCallbacks;

  beforeEach(() => {
    callbacks = {
      onTabCreated: jest.fn(),
      onTabSwitched: jest.fn(),
      onTabClosed: jest.fn(),
      onTabStreamingChanged: jest.fn(),
      onTabTitleChanged: jest.fn(),
      onTabAttentionChanged: jest.fn(),
    };
  });

  describe('createTab', () => {
    it('should create a new tab', async () => {
      const manager = createManager({ callbacks });

      const tab = await manager.createTab();

      expect(tab).toBeDefined();
      expect(mockCreateTab).toHaveBeenCalled();
      expect(mockInitializeTabUI).toHaveBeenCalled();
      expect(mockInitializeTabControllers).toHaveBeenCalled();
      expect(mockWireTabInputEvents).toHaveBeenCalled();
    });

    it('should call onTabCreated callback', async () => {
      const manager = createManager({ callbacks });

      await manager.createTab();

      expect(callbacks.onTabCreated).toHaveBeenCalled();
    });

    it('should forward blank-tab draft settings changes', async () => {
      callbacks.onTabDraftSettingsChanged = jest.fn();
      const manager = createManager({
        callbacks,
        tabFactory: () => createMockTabData({ id: 'tab-1' }),
      });

      await manager.createTab();

      const options = mockInitializeTabUI.mock.calls[0][2];
      options.onDraftSettingsChanged('codex', {
        model: DEFAULT_CODEX_PRIMARY_MODEL,
        effortLevel: 'high',
      });

      expect(callbacks.onTabDraftSettingsChanged).toHaveBeenCalledWith(
        'tab-1',
        'codex',
        {
          model: DEFAULT_CODEX_PRIMARY_MODEL,
          effortLevel: 'high',
        },
      );
    });

    it('should activate first tab automatically', async () => {
      const manager = createManager({ callbacks });

      await manager.createTab();

      expect(mockActivateTab).toHaveBeenCalled();
      // Service initialization is now lazy (on first query), not on switch
      expect(mockInitializeTabService).not.toHaveBeenCalled();
    });
    it('clamps configured max tabs above ten to ten', async () => {
      const manager = createManager({
        callbacks,
        plugin: createMockPlugin({ settings: { maxTabs: 12 } }),
      });

      for (let i = 0; i < 10; i++) {
        await manager.createTab();
      }

      expect(await manager.createTab()).toBeNull();
      expect(manager.getTabCount()).toBe(10);
    });

    it('should use provided tab ID for restoration', async () => {
      const manager = createManager({ callbacks });
      mockCreateTab.mockImplementationOnce(() =>
        createMockTabData({ id: 'restored-tab-id' })
      );

      await manager.createTab('conv-123', 'restored-tab-id');

      expect(mockCreateTab).toHaveBeenCalledWith(
        expect.objectContaining({ tabId: 'restored-tab-id' })
      );
    });
  });

  describe('switchToTab', () => {
    it('should switch to existing tab', async () => {
      const manager = createManager({ callbacks });

      const tab1 = await manager.createTab();
      const tab2 = await manager.createTab();

      // First, switch to tab2 to make it active (tab1 is active after creation)
      await manager.switchToTab(tab2!.id);

      jest.clearAllMocks();

      await manager.switchToTab(tab1!.id);

      expect(mockDeactivateTab).toHaveBeenCalled();
      expect(mockActivateTab).toHaveBeenCalled();
      expect(callbacks.onTabSwitched).toHaveBeenCalled();
    });

    it('should not switch to non-existent tab', async () => {
      const manager = createManager({ callbacks });
      await manager.createTab();

      jest.clearAllMocks();
      await manager.switchToTab('non-existent-id');

      expect(mockActivateTab).not.toHaveBeenCalled();
    });

    it('should NOT initialize service on switch (lazy until first query)', async () => {
      const manager = createManager({ callbacks });

      await manager.createTab();

      // Service initialization is now lazy (on first query), not on switch
      expect(mockInitializeTabService).not.toHaveBeenCalled();
    });

    it('restores the conversation binding when projection hydration wins the tab-load race', async () => {
      const tab = createMockTabData({
        id: 'restored-tab',
        conversationId: 'conv-restored',
        state: {
          currentConversationId: null,
          messages: [{ id: 'message-1', role: 'user', content: 'Already projected' }],
        },
      });
      const manager = createManager({
        callbacks,
        plugin: createMockPlugin({
          getConversationById: jest.fn().mockResolvedValue({
            id: 'conv-restored',
            providerId: 'claude',
            messages: [],
          }),
        }),
        tabFactory: () => tab,
      });

      await manager.createTab('conv-restored');

      expect(tab.controllers.conversationController.switchTo).toHaveBeenCalledWith(
        'conv-restored',
      );
    });
  });

  describe('closeTab', () => {
    it('should close a tab', async () => {
      const manager = createManager({ callbacks });

      const tab1 = await manager.createTab();
      await manager.createTab(); // Need at least 2 tabs to close one

      const closed = await manager.closeTab(tab1!.id);

      expect(closed).toBe(true);
      expect(mockDestroyTab).toHaveBeenCalled();
      expect(callbacks.onTabClosed).toHaveBeenCalledWith(tab1!.id);
    });

    it('should not close streaming tab unless forced', async () => {
      const streamingTab = createMockTabData({
        id: 'streaming-tab',
        state: { isStreaming: true },
      });
      mockCreateTab.mockReturnValueOnce(streamingTab);

      const manager = createManager({ callbacks });
      await manager.createTab();

      const closed = await manager.closeTab('streaming-tab');

      expect(closed).toBe(false);
      expect(mockDestroyTab).not.toHaveBeenCalled();
    });

    it('should close streaming tab when forced', async () => {
      const streamingTab = createMockTabData({
        id: 'streaming-tab',
        state: { isStreaming: true },
      });
      mockCreateTab.mockReturnValueOnce(streamingTab);

      const manager = createManager({ callbacks });
      await manager.createTab();
      await manager.createTab(); // Need second tab

      const closed = await manager.closeTab('streaming-tab', true);

      expect(closed).toBe(true);
      expect(mockDestroyTab).toHaveBeenCalled();
    });

    it('should switch to another tab after closing active tab', async () => {
      const manager = createManager({ callbacks });

      // Create two tabs (variables intentionally unused - we just need tabs to exist)
      await manager.createTab();
      await manager.createTab();

      // Close active tab
      await manager.closeTab(manager.getActiveTabId()!);

      // Should have switched to remaining tab
      expect(manager.getTabCount()).toBe(1);
    });

    it('should prefer previous tab when closing a middle tab', async () => {
      const manager = createManager({ callbacks });

      const tab1 = await manager.createTab();
      const tab2 = await manager.createTab();
      await manager.createTab();

      await manager.switchToTab(tab2!.id);

      const switchSpy = jest.spyOn(manager, 'switchToTab');

      await manager.closeTab(tab2!.id);

      expect(switchSpy).toHaveBeenCalledWith(tab1!.id);
    });

    it('should fall back to next tab when closing the first tab', async () => {
      const manager = createManager({ callbacks });

      const tab1 = await manager.createTab();
      const tab2 = await manager.createTab();
      await manager.createTab();

      await manager.switchToTab(tab1!.id);

      const switchSpy = jest.spyOn(manager, 'switchToTab');

      await manager.closeTab(tab1!.id);

      expect(switchSpy).toHaveBeenCalledWith(tab2!.id);
    });

    it('should create new tab if all tabs are closed', async () => {
      const manager = createManager({ callbacks });

      const tab = await manager.createTab();
      await manager.closeTab(tab!.id, true);

      expect(manager.getTabCount()).toBe(1);
    });

    it('should save conversation before closing', async () => {
      const mockSave = jest.fn().mockResolvedValue(undefined);
      const tabWithSave = createMockTabData({ id: 'tab-with-save' });
      tabWithSave.controllers.conversationController.save = mockSave;

      mockCreateTab.mockReturnValueOnce(tabWithSave);

      const manager = createManager({ callbacks });
      await manager.createTab();
      await manager.createTab(); // Need second tab

      await manager.closeTab('tab-with-save', true);

      expect(mockSave).toHaveBeenCalled();
    });

    it('asks again after the save whether the tab may still close, and keeps it if not', async () => {
      let finishSave: () => void = () => undefined;
      const save = jest.fn(() => new Promise<void>(resolve => { finishSave = resolve; }));
      const tabWithSave = createMockTabData({ id: 'tab-saving' });
      tabWithSave.controllers.conversationController.save = save;
      mockCreateTab.mockReturnValueOnce(tabWithSave);
      const manager = createManager({ callbacks });
      await manager.createTab();
      await manager.createTab();
      let mayClose = true;
      const stillClosable = jest.fn(() => mayClose);

      const closing = manager.closeTab('tab-saving', false, stillClosable);
      await Promise.resolve();
      expect(save).toHaveBeenCalled();
      expect(stillClosable).not.toHaveBeenCalled();
      mayClose = false;
      finishSave();

      await expect(closing).resolves.toBe(false);
      expect(stillClosable).toHaveBeenCalledTimes(1);
      expect(manager.getTab('tab-saving')).not.toBeNull();
      expect(mockDestroyTab).not.toHaveBeenCalled();
    });

    it('should switch to next tab when closing first tab', async () => {
      const manager = createManager({ callbacks });

      const tab1 = await manager.createTab();
      const tab2 = await manager.createTab();
      await manager.createTab(); // tab-3

      await manager.switchToTab(tab1!.id);
      expect(manager.getActiveTabId()).toBe(tab1!.id);

      await manager.closeTab(tab1!.id);

      // Should switch to tab-2 (next tab, not previous since there is none)
      expect(manager.getActiveTabId()).toBe(tab2!.id);
    });

    it('should switch to previous tab when closing middle tab', async () => {
      const manager = createManager({ callbacks });

      const tab1 = await manager.createTab();
      const tab2 = await manager.createTab();
      await manager.createTab(); // tab-3

      await manager.switchToTab(tab2!.id);
      expect(manager.getActiveTabId()).toBe(tab2!.id);

      await manager.closeTab(tab2!.id);

      // Should switch to tab-1 (previous tab)
      expect(manager.getActiveTabId()).toBe(tab1!.id);
    });

    it('should switch to previous tab when closing last tab in list', async () => {
      const manager = createManager({ callbacks });

      await manager.createTab(); // tab-1
      const tab2 = await manager.createTab();
      const tab3 = await manager.createTab();

      await manager.switchToTab(tab3!.id);
      expect(manager.getActiveTabId()).toBe(tab3!.id);

      await manager.closeTab(tab3!.id);

      // Should switch to tab-2 (previous tab)
      expect(manager.getActiveTabId()).toBe(tab2!.id);
    });
  });
});

describe('TabManager - Browser-style tab actions', () => {
  let callbacks: TabManagerCallbacks;

  beforeEach(() => {
    callbacks = {
      onTabCreated: jest.fn(),
      onTabSwitched: jest.fn(),
      onTabClosed: jest.fn(),
      onTabStreamingChanged: jest.fn(),
      onTabTitleChanged: jest.fn(),
      onTabAttentionChanged: jest.fn(),
      onTabOrderChanged: jest.fn(),
    };
  });

  it('restores a closed tab at its original position with its draft', async () => {
    const manager = createManager({ callbacks });
    let counter = 0;
    mockCreateTab.mockImplementation((config: any) => createMockTabData({
      id: config.tabId ?? `tab-${++counter}`,
      conversationId: config.conversation?.id ?? null,
    }));

    await manager.createTab();
    const middle = await manager.createTab();
    await manager.createTab();
    middle!.dom.inputEl.value = 'unfinished thought';
    await manager.switchToTab(middle!.id);

    const snapshot = await manager.closeTabForUndo(middle!.id);

    expect(snapshot).toEqual(expect.objectContaining({
      tabId: middle!.id,
      index: 1,
      wasActive: true,
      inputValue: 'unfinished thought',
    }));
    expect(manager.getTabIds()).toEqual(['tab-1', 'tab-3']);

    const restored = await manager.restoreClosedTabs([snapshot!]);

    expect(restored).toHaveLength(1);
    expect(manager.getTabIds()).toEqual(['tab-1', 'tab-2', 'tab-3']);
    expect(manager.getTab('tab-2')?.dom.inputEl.value).toBe('unfinished thought');
    expect(manager.getActiveTabId()).toBe('tab-2');
  });

  it('renames blank tabs locally and conversation tabs through storage', async () => {
    const renameConversation = jest.fn().mockResolvedValue(undefined);
    const plugin = createMockPlugin({ renameConversation });
    const manager = createManager({ plugin, callbacks });
    let counter = 0;
    mockCreateTab.mockImplementation((config: any) => createMockTabData({
      id: `tab-${++counter}`,
      conversationId: config.conversation?.id ?? null,
    }));

    const blank = await manager.createTab();
    await manager.renameTab(blank!.id, '  Research  ');

    expect(blank!.titleOverride).toBe('Research');
    expect(callbacks.onTabTitleChanged).toHaveBeenCalledWith(blank!.id, 'Test Tab');

    plugin.getConversationById.mockResolvedValue({ id: 'conv-1' });
    const bound = await manager.createTab('conv-1');
    await manager.renameTab(bound!.id, '  Finished research  ');

    expect(renameConversation).toHaveBeenCalledWith('conv-1', 'Finished research', 'manual');

    await manager.renameTab(bound!.id, `  ${'x'.repeat(120)}  `);
    expect(renameConversation).toHaveBeenLastCalledWith('conv-1', 'x'.repeat(100), 'manual');
  });

  it('reports where the displayed name of a tab came from', async () => {
    const plugin = createMockPlugin({
      getConversationSync: jest.fn().mockReturnValue({ id: 'conv-1', titleSource: 'model' }),
      renameConversation: jest.fn(),
    });
    const manager = createManager({ plugin });
    let counter = 0;
    mockCreateTab.mockImplementation((config: any) => createMockTabData({
      id: `tab-${++counter}`,
      conversationId: config.conversation?.id ?? null,
    }));

    plugin.getConversationById.mockResolvedValue({ id: 'conv-1' });
    const bound = await manager.createTab('conv-1');
    expect(manager.getTabTitleSource(bound!.id)).toBe('model');

    // A tab-local name is the user's, whatever the conversation last recorded.
    bound!.titleOverride = 'By hand';
    expect(manager.getTabTitleSource(bound!.id)).toBe('manual');

    const blank = await manager.createTab();
    expect(manager.getTabTitleSource(blank!.id)).toBeUndefined();
    expect(manager.getTabTitleSource('tab-missing')).toBeUndefined();
  });

  it('duplicates a bound tab into an independent conversation next to the source', async () => {
    const original = {
      id: 'conv-1',
      providerId: 'codex',
      model: 'gpt-5.6',
      currentNote: 'Notes/Test.md',
      externalContextPaths: ['Notes'],
      usage: { inputTokens: 12 },
      enabledMcpServers: ['vault'],
      orchestratorMode: false,
    };
    const createConversation = jest.fn().mockResolvedValue({
      id: 'conv-copy',
      providerId: 'codex',
      model: 'gpt-5.6',
    });
    const updateConversation = jest.fn().mockResolvedValue(undefined);
    const deleteConversation = jest.fn().mockResolvedValue(undefined);
    const plugin = createMockPlugin({
      getConversationById: jest.fn().mockImplementation(async (id: string) => (
        id === 'conv-1' ? original : { ...original, id }
      )),
      getConversationSync: jest.fn().mockReturnValue(original),
      createConversation,
      updateConversation,
      deleteConversation,
    });
    const manager = createManager({ plugin, callbacks });
    let counter = 0;
    mockCreateTab.mockImplementation((config: any) => createMockTabData({
      id: `tab-${++counter}`,
      conversationId: config.conversation?.id ?? null,
      state: {
        // Bound: it has read its conversation, which is what a duplicate copies.
        currentConversationId: config.conversation?.id ?? null,
        messages: config.conversation?.id === 'conv-1'
          ? [{ id: 'message-1', role: 'user', content: 'Copy me' }]
          : [],
      },
    }));

    const source = await manager.createTab('conv-1');
    await manager.createTab();
    const duplicate = await manager.duplicateTab(source!.id);

    expect(createConversation).toHaveBeenCalledWith({
      providerId: 'codex',
      model: 'gpt-5.6',
      projectId: null,
    });
    expect(updateConversation).toHaveBeenCalledWith(
      'conv-copy',
      expect.objectContaining({
        title: 'Copy of Test Tab',
        messages: [{ id: 'message-1', role: 'user', content: 'Copy me' }],
      }),
    );
    expect(duplicate?.conversationId).toBe('conv-copy');
    expect(manager.getTabIds()).toEqual([source!.id, duplicate!.id, 'tab-2']);
    expect(deleteConversation).not.toHaveBeenCalled();
  });

  it('does not duplicate a tab when the configured tab cap is reached', async () => {
    const manager = createManager({
      plugin: createMockPlugin({ settings: { maxTabs: 1 } }),
    });
    const tab = await manager.createTab();

    await expect(manager.duplicateTab(tab!.id)).resolves.toBeNull();
    expect(manager.getTabCount()).toBe(1);
  });

  it('fails the duplicate, rather than answering as if the tab limit was reached, when the conversation is not found', async () => {
    const createConversation = jest.fn();
    const plugin = createMockPlugin({
      getConversationById: jest.fn().mockResolvedValue({ id: 'conv-1' }),
      // Gone from the store, for instance deleted while the tab was open.
      getConversationSync: jest.fn().mockReturnValue(null),
      createConversation,
    });
    const manager = createManager({ plugin });
    mockCreateTab.mockImplementation((config: any) => createMockTabData({
      id: 'tab-1',
      conversationId: config.conversation?.id ?? null,
      state: { currentConversationId: config.conversation?.id ?? null },
    }));
    const source = await manager.createTab('conv-1');

    // `null` is what the view reads as "no room for another tab".
    await expect(manager.duplicateTab(source!.id)).rejects.toThrow();
    expect(createConversation).not.toHaveBeenCalled();
    expect(manager.getTabCount()).toBe(1);
  });
});

describe('TabManager - Tab Queries', () => {
  let manager: TabManager;

  beforeEach(async () => {
    manager = createManager();
    await manager.createTab();
  });

  describe('getActiveTab', () => {
    it('should return the active tab', () => {
      const activeTab = manager.getActiveTab();
      expect(activeTab).toBeDefined();
    });
  });

  describe('getActiveTabId', () => {
    it('should return the active tab ID', () => {
      const activeTabId = manager.getActiveTabId();
      expect(activeTabId).toBeDefined();
    });
  });

  describe('getTab', () => {
    it('should return tab by ID', () => {
      const activeTabId = manager.getActiveTabId()!;
      const tab = manager.getTab(activeTabId);
      expect(tab).toBeDefined();
      expect(tab?.id).toBe(activeTabId);
    });

    it('should return null for non-existent tab', () => {
      const tab = manager.getTab('non-existent');
      expect(tab).toBeNull();
    });
  });

  describe('getAllTabs', () => {
    it('should return all tabs', async () => {
      await manager.createTab();
      await manager.createTab();

      const tabs = manager.getAllTabs();
      expect(tabs.length).toBe(3);
    });
  });

  describe('getTabCount', () => {
    it('should return correct count', async () => {
      expect(manager.getTabCount()).toBe(1);

      await manager.createTab();
      expect(manager.getTabCount()).toBe(2);
    });
  });

  describe('canCreateTab', () => {
    it('should return true when under limit', () => {
      expect(manager.canCreateTab()).toBe(true);
    });
  });
});

describe('TabManager - Tab Bar Data', () => {
  let manager: TabManager;

  beforeEach(async () => {
    manager = createManager({
      tabFactory: (n) => createMockTabData({
        id: `tab-${n}`,
        state: {
          isStreaming: n === 2,
          needsAttention: n === 3,
        },
      }),
    });
  });

  describe('getTabBarItems', () => {
    it('should return tab bar items with correct structure', async () => {
      await manager.createTab();
      await manager.createTab();

      const items = manager.getTabBarItems();

      expect(items.length).toBe(2);
      expect(items[0]).toHaveProperty('id');
      expect(items[0]).toHaveProperty('index');
      expect(items[0]).toHaveProperty('title');
      expect(items[0]).toHaveProperty('providerId');
      expect(items[0]).toHaveProperty('isActive');
      expect(items[0]).toHaveProperty('isStreaming');
      expect(items[0]).toHaveProperty('needsAttention');
      expect(items[0]).toHaveProperty('canClose');
    });

    it('should have 1-based indices', async () => {
      await manager.createTab();
      await manager.createTab();
      await manager.createTab();

      const items = manager.getTabBarItems();

      expect(items[0].index).toBe(1);
      expect(items[1].index).toBe(2);
      expect(items[2].index).toBe(3);
    });

    it('should mark streaming tabs', async () => {
      await manager.createTab(); // Not streaming
      await manager.createTab(); // Streaming

      const items = manager.getTabBarItems();

      expect(items[0].isStreaming).toBe(false);
      expect(items[1].isStreaming).toBe(true);
    });

    it('should resolve badge provider from the live tab context', async () => {
      manager = createManager({
        plugin: createMockPlugin({
          getConversationSync: jest.fn().mockImplementation((conversationId: string) => (
            conversationId === 'conv-codex'
              ? { id: 'conv-codex', providerId: 'codex' }
              : null
          )),
        }),
        tabFactory: () => createMockTabData({
          id: 'tab-1',
          providerId: 'claude',
          conversationId: 'conv-codex',
          state: { isStreaming: true },
        }),
      });

      await manager.createTab();

      const items = manager.getTabBarItems();

      expect(items[0].providerId).toBe('codex');
    });

    // **Two suites were deleted here.** They covered `createWorkerTab` and the
    // orchestrator/worker tab-bar badges, and a worker is not a tab any more: an
    // approved plan dispatches a durable agent per task, each into its own
    // conversation, owned by the conversation the person is looking at. What
    // they were really asserting — that a fleet does not eat the user's tab
    // budget — is true now because there is no fleet of tabs to count.
    //
    // What replaced them: `tests/unit/app/agents/ConversationAgentDispatcher.test.ts`.
  });

});

describe('TabManager - Conversation Management', () => {
  let manager: TabManager;
  let plugin: any;

  beforeEach(async () => {
    plugin = createMockPlugin();
    manager = createManager({ plugin });
    await manager.createTab();
  });

  describe('openConversation', () => {
    it('should switch to tab if conversation is already open', async () => {
      const tabWithConv = createMockTabData({
        id: 'tab-with-conv',
        conversationId: 'conv-123',
      });
      mockCreateTab.mockReturnValueOnce(tabWithConv);
      await manager.createTab();

      const switchSpy = jest.spyOn(manager, 'switchToTab');
      await manager.openConversation('conv-123');

      expect(switchSpy).toHaveBeenCalledWith('tab-with-conv');
    });

    it('should create new tab when preferNewTab is true', async () => {
      plugin.getConversationById.mockResolvedValue({ id: 'conv-new' });

      await manager.openConversation('conv-new', true);

      expect(mockCreateTab).toHaveBeenCalledWith(
        expect.objectContaining({
          conversation: { id: 'conv-new' },
        })
      );
    });

    it('should focus the existing tab when a new-tab request targets an open conversation', async () => {
      const tabWithConv = createMockTabData({
        id: 'tab-with-conv',
        conversationId: 'conv-123',
      });
      mockCreateTab.mockReturnValueOnce(tabWithConv);
      await manager.createTab();
      plugin.getConversationById.mockResolvedValue({ id: 'conv-123' });

      const createCallCount = mockCreateTab.mock.calls.length;
      const switchSpy = jest.spyOn(manager, 'switchToTab');
      await manager.openConversation('conv-123', { preferNewTab: true, activate: true });

      expect(mockCreateTab).toHaveBeenCalledTimes(createCallCount);
      expect(switchSpy).toHaveBeenCalledWith('tab-with-conv');
    });

    it('opens a stored conversation unfocused with its stored role, and leaves the tab unbound until shown', async () => {
      // docs/inbox-design.md §9 step 3, the probes behind resuming a closed
      // thread. The role comes with the stored conversation (Tab.createTab
      // takes it from there). But a tab opened with `activate: false` is not
      // switched to, so its chat state holds no conversation yet: a send from
      // it would carry no native session. Delivery binds it first.
      const role = { notePath: 'Roles/PM.md' };
      plugin.getConversationById.mockResolvedValue({ id: 'conv-closed', role });
      const initialActiveTabId = manager.getActiveTabId();

      const tab = await manager.createTab('conv-closed', undefined, { activate: false, bypassTabLimit: true });

      expect(mockCreateTab).toHaveBeenLastCalledWith(expect.objectContaining({
        conversation: { id: 'conv-closed', role },
      }));
      expect(manager.getActiveTabId()).toBe(initialActiveTabId);
      expect(tab?.controllers.conversationController?.switchTo).not.toHaveBeenCalled();
      expect(tab?.state.currentConversationId).toBeNull();
    });

    it('should create a background tab without switching focus', async () => {
      plugin.getConversationById.mockResolvedValue({ id: 'conv-background' });
      const initialActiveTabId = manager.getActiveTabId();

      await manager.openConversation('conv-background', {
        preferNewTab: true,
        activate: false,
      });

      expect(mockCreateTab).toHaveBeenCalledWith(
        expect.objectContaining({
          conversation: { id: 'conv-background' },
        })
      );
      expect(manager.getActiveTabId()).toBe(initialActiveTabId);
    });

    it('should check for cross-view duplicates before honoring a new-tab request', async () => {
      plugin.findConversationAcrossViews.mockReturnValue({
        view: { leaf: { id: 'other-leaf' }, getTabManager: () => ({ switchToTab: jest.fn() }) },
        tabId: 'other-tab',
      });

      const createCallCount = mockCreateTab.mock.calls.length;
      await manager.openConversation('conv-123', { preferNewTab: true });

      expect(plugin.app.workspace.revealLeaf).toHaveBeenCalledWith({ id: 'other-leaf' });
      expect(mockCreateTab).toHaveBeenCalledTimes(createCallCount);
    });
  });

  describe('createNewConversation', () => {
    it('should create new conversation in active tab', async () => {
      const activeTab = manager.getActiveTab();
      const createNew = jest.fn().mockResolvedValue(undefined);
      activeTab!.controllers.conversationController = { createNew } as any;

      await manager.createNewConversation();

      expect(createNew).toHaveBeenCalled();
    });
  });
});

describe('TabManager - Persistence', () => {
  let manager: TabManager;

  beforeEach(async () => {
    manager = createManager({
      tabFactory: (n) => createMockTabData({
        id: `tab-${n}`,
        conversationId: n === 2 ? 'conv-456' : null,
      }),
    });
  });

  describe('getPersistedState', () => {
    it('should return current tab state for persistence', async () => {
      await manager.createTab();
      await manager.createTab();

      const state = manager.getPersistedState();

      expect(state.openTabs).toHaveLength(2);
      expect(state.activeTabId).toBeDefined();
      expect(state.openTabs[0]).toHaveProperty('tabId');
      expect(state.openTabs[0]).toHaveProperty('conversationId');
    });

    it('should persist draftModel for blank tabs', async () => {
      const blankManager = createManager({
        tabFactory: () => createMockTabData({
          id: 'blank-opencode',
          conversationId: null,
          lifecycleState: 'blank',
          draftModel: 'opencode:google/gemini-3.1-pro-preview',
          providerId: 'opencode',
        }),
      });

      await blankManager.createTab();

      expect(blankManager.getPersistedState()).toEqual({
        activeTabId: 'blank-opencode',
        openTabs: [{
          tabId: 'blank-opencode',
          conversationId: null,
          draftModel: 'opencode:google/gemini-3.1-pro-preview',
        }],
      });
    });

    it('should persist draft settings and orchestrator mode for blank tabs', async () => {
      const blankManager = createManager({
        tabFactory: () => createMockTabData({
          id: 'blank-codex',
          conversationId: null,
          lifecycleState: 'blank',
          draftModel: DEFAULT_CODEX_PRIMARY_MODEL,
          draftSettings: {
            model: DEFAULT_CODEX_PRIMARY_MODEL,
            effortLevel: 'high',
            serviceTier: 'fast',
            permissionMode: 'plan',
          },
          orchestratorMode: true,
          providerId: 'codex',
        }),
      });

      await blankManager.createTab();

      expect(blankManager.getPersistedState()).toEqual({
        activeTabId: 'blank-codex',
        openTabs: [{
          tabId: 'blank-codex',
          conversationId: null,
          draftModel: DEFAULT_CODEX_PRIMARY_MODEL,
          draftSettings: {
            model: DEFAULT_CODEX_PRIMARY_MODEL,
            effortLevel: 'high',
            serviceTier: 'fast',
            permissionMode: 'plan',
          },
          orchestratorMode: true,
        }],
      });
    });
  });

  describe('restoreState', () => {
    it('should restore tabs from persisted state', async () => {
      const persistedState: PersistedTabManagerState = {
        openTabs: [
          { tabId: 'restored-1', conversationId: 'conv-1' },
          { tabId: 'restored-2', conversationId: 'conv-2' },
        ],
        activeTabId: 'restored-2',
      };

      await manager.restoreState(persistedState);

      expect(mockCreateTab).toHaveBeenCalledTimes(2);
    });

    it('should restore draftModel for blank tabs', async () => {
      const persistedState: PersistedTabManagerState = {
        openTabs: [
          {
            tabId: 'restored-blank',
            conversationId: null,
            draftModel: 'opencode:google/gemini-3.1-pro-preview',
          },
        ],
        activeTabId: 'restored-blank',
      };

      await manager.restoreState(persistedState);

      expect(mockCreateTab).toHaveBeenCalledWith(expect.objectContaining({
        tabId: 'restored-blank',
        draftModel: 'opencode:google/gemini-3.1-pro-preview',
      }));
    });

    it('should restore the name a user gave a blank tab', async () => {
      mockCreateTab.mockImplementation((opts: any) =>
        createMockTabData({ id: opts.tabId || 'default-tab' })
      );

      await manager.restoreState({
        openTabs: [{ tabId: 'restored-blank', conversationId: null, titleOverride: 'Research' }],
        activeTabId: 'restored-blank',
      });

      expect(manager.getTab('restored-blank')?.titleOverride).toBe('Research');
    });

    it('should restore draft settings and orchestrator mode for blank tabs', async () => {
      const draftSettings = {
        model: DEFAULT_CODEX_PRIMARY_MODEL,
        effortLevel: 'high',
        serviceTier: 'fast',
        permissionMode: 'plan',
      };
      const persistedState = {
        openTabs: [
          {
            tabId: 'restored-blank',
            conversationId: null,
            draftModel: DEFAULT_CODEX_PRIMARY_MODEL,
            draftSettings,
            orchestratorMode: true,
          },
        ],
        activeTabId: 'restored-blank',
      } as PersistedTabManagerState;

      await manager.restoreState(persistedState);

      expect(mockCreateTab).toHaveBeenCalledWith(expect.objectContaining({
        tabId: 'restored-blank',
        draftModel: DEFAULT_CODEX_PRIMARY_MODEL,
        draftSettings,
        orchestratorMode: true,
      }));
    });

    it('should switch to previously active tab', async () => {
      mockCreateTab.mockImplementation((opts: any) =>
        createMockTabData({ id: opts.tabId || 'default-tab' })
      );

      const persistedState: PersistedTabManagerState = {
        openTabs: [
          { tabId: 'restored-1', conversationId: null },
          { tabId: 'restored-2', conversationId: null },
        ],
        activeTabId: 'restored-2',
      };

      await manager.restoreState(persistedState);

      expect(manager.getActiveTabId()).toBe('restored-2');
    });

    it('should create default tab if no tabs restored', async () => {
      // Reset mock to return valid tab data
      mockCreateTab.mockReturnValue(createMockTabData({ id: 'default-tab' }));

      await manager.restoreState({ openTabs: [], activeTabId: null });

      expect(mockCreateTab).toHaveBeenCalled();
      expect(manager.getTabCount()).toBe(1);
    });

    it('should handle tab restoration errors gracefully', async () => {
      let callCount = 0;
      mockCreateTab.mockImplementation(() => {
        callCount++;
        if (callCount === 1) {
          throw new Error('Tab creation failed');
        }
        return createMockTabData({ id: `tab-${callCount}` });
      });

      const persistedState: PersistedTabManagerState = {
        openTabs: [
          { tabId: 'fail-tab', conversationId: null },
          { tabId: 'success-tab', conversationId: null },
        ],
        activeTabId: null,
      };

      // Should not throw
      await expect(manager.restoreState(persistedState)).resolves.not.toThrow();

      // Should have created at least one tab
      expect(manager.getTabCount()).toBeGreaterThanOrEqual(1);
    });

    it('records debug log when a persisted tab cannot be restored', async () => {
      const recordDebugLog = jest.fn();
      const plugin = createMockPlugin({ recordDebugLog });
      manager = createManager({ plugin });
      let callCount = 0;
      mockCreateTab.mockImplementation(() => {
        callCount++;
        if (callCount === 1) {
          throw new Error('Tab creation failed');
        }
        return createMockTabData({ id: 'fallback-tab' });
      });

      await manager.restoreState({
        openTabs: [{ tabId: 'failed-tab', conversationId: 'conv-1' }],
        activeTabId: 'failed-tab',
      });

      expect(recordDebugLog).toHaveBeenCalledWith(expect.objectContaining({
        data: expect.objectContaining({
          hasConversation: true,
          reason: 'create_failed',
          tabIndex: 0,
        }),
        event: 'tab.failed',
        level: 'warn',
        scope: 'tabs.restore',
      }));
    });

    it('records debug log when the restored active tab cannot switch conversations', async () => {
      const recordDebugLog = jest.fn();
      const plugin = createMockPlugin({
        getConversationById: jest.fn().mockResolvedValue({
          id: 'conv-1',
          providerId: 'claude',
          messages: [],
        }),
        recordDebugLog,
      });
      const switchTo = jest.fn().mockRejectedValue(new Error('Switch failed'));
      manager = createManager({ plugin });
      mockCreateTab.mockImplementation((opts: any) => createMockTabData({
        id: opts.tabId,
        conversationId: opts.conversation?.id ?? null,
        controllers: {
          conversationController: {
            initializeWelcome: jest.fn(),
            refreshSessionRestartNotice: jest.fn(),
            save: jest.fn().mockResolvedValue(undefined),
            switchTo,
          },
        },
      }));

      await manager.restoreState({
        openTabs: [{ tabId: 'restored-tab', conversationId: 'conv-1' }],
        activeTabId: 'restored-tab',
      });

      expect(recordDebugLog).toHaveBeenCalledWith(expect.objectContaining({
        data: expect.objectContaining({
          reason: 'switch_failed',
          restoredTabCount: 1,
        }),
        event: 'switch.failed',
        level: 'warn',
        scope: 'tabs.restore',
      }));
    });

    it('keeps non-active restored pre-session OpenCode tabs cold until the final active tab is chosen', async () => {
      const runtimeCommandLoader = {
        isAvailable: jest.fn().mockReturnValue(true),
        loadCommands: jest.fn().mockResolvedValue([{ id: 'acp:review', name: 'review', content: '' }]),
      };
      const mockCatalog = {
        setRuntimeCommands: jest.fn(),
      };

      installWorkspaceServices('opencode', {
        commandCatalog: mockCatalog as any,
        runtimeCommandLoader: runtimeCommandLoader,
      });
      mockGetCapabilities.mockImplementation((providerId: string) => ({
        providerId,
        supportsPersistentRuntime: true,
        supportsNativeHistory: true,
        supportsPlanMode: providerId === 'claude',
        supportsRewind: providerId === 'claude',
        supportsFork: providerId === 'claude',
        supportsProviderCommands: providerId === 'opencode' || providerId === 'claude',
        reasoningControl: providerId === 'opencode' ? 'effort' : 'none',
      }));

      const plugin = createMockPlugin({
        getConversationById: jest.fn().mockImplementation(async (conversationId: string) => {
          if (conversationId === 'conv-opencode') {
            return {
              id: 'conv-opencode',
              messages: [{ id: 'm1' }],
              providerState: {},
              sessionId: null,
            };
          }

          return {
            id: 'conv-claude',
            messages: [],
            providerState: {},
            sessionId: 'session-1',
          };
        }),
      });
      const manager = createManager({
        plugin,
        tabFactory: (n) => createMockTabData({
          id: n === 1 ? 'restored-opencode' : 'restored-claude',
          providerId: n === 1 ? 'opencode' : 'claude',
          conversationId: n === 1 ? 'conv-opencode' : 'conv-claude',
          lifecycleState: 'bound_cold',
          ui: {
            externalContextSelector: {
              getExternalContexts: jest.fn().mockReturnValue([]),
            },
          },
        }),
      });

      await manager.restoreState({
        openTabs: [
          { tabId: 'restored-opencode', conversationId: 'conv-opencode' },
          { tabId: 'restored-claude', conversationId: 'conv-claude' },
        ],
        activeTabId: 'restored-claude',
      });
      await flushMicrotasks();

      expect(manager.getActiveTabId()).toBe('restored-claude');
      expect(runtimeCommandLoader.loadCommands).not.toHaveBeenCalled();
      expect(mockCatalog.setRuntimeCommands).not.toHaveBeenCalled();
    });
  });
});

/**
 * Every chat view restores from the one saved tab state. A conversation is
 * mounted once (`docs/inbox-design.md` §2): a view that restores after
 * another — a deferred view loaded later, or two loaded together — leaves out
 * the conversations the other already holds.
 */
describe('TabManager - restoring in two views', () => {
  const saved: PersistedTabManagerState = {
    openTabs: [
      { tabId: 'tab-a', conversationId: 'conv-a' },
      { tabId: 'tab-b', conversationId: 'conv-b' },
    ],
    activeTabId: 'tab-a',
  };

  function twoViews() {
    jest.clearAllMocks();
    let blank = 0;
    mockCreateTab.mockImplementation((opts: any) => createMockTabData({
      id: opts.tabId ?? `blank-${++blank}`,
      conversationId: opts.conversation?.id ?? null,
    }));
    const views: any[] = [];
    const plugin = createMockPlugin({
      // Read from the vault, as the real one does: restores in two views interleave here.
      getConversationById: jest.fn(async (id: string) => {
        await Promise.resolve();
        return { id, messages: [] };
      }),
      getAllViews: () => views,
    });
    const make = (leafId: string): TabManager => {
      const view: any = { leaf: { id: leafId }, getTabManager: () => manager };
      const manager: TabManager = new TabManager(plugin, createMockMcpManager(), createMockEl(), view);
      views.push(view);
      return manager;
    };
    return { first: make('leaf-1'), second: make('leaf-2') };
  }

  function holding(managers: TabManager[], conversationId: string): number {
    return managers.flatMap(manager => manager.getAllTabs())
      .filter(tab => tab.conversationId === conversationId).length;
  }

  it('leaves out the conversations a view restored earlier holds (a deferred view loaded later)', async () => {
    const { first, second } = twoViews();

    await first.restoreState(saved);
    await second.restoreState(saved);

    expect(holding([first, second], 'conv-a')).toBe(1);
    expect(holding([first, second], 'conv-b')).toBe(1);
    expect(first.getAllTabs().map(tab => tab.conversationId)).toEqual(['conv-a', 'conv-b']);
    // The later view still has a tab to show.
    expect(second.getTabCount()).toBe(1);
    expect(second.getAllTabs()[0].conversationId).toBeNull();
  });

  it('mounts each conversation once when two views restore together (two deferred views loaded at once)', async () => {
    const { first, second } = twoViews();

    await Promise.all([first.restoreState(saved), second.restoreState(saved)]);

    expect(holding([first, second], 'conv-a')).toBe(1);
    expect(holding([first, second], 'conv-b')).toBe(1);
    expect(first.getTabCount()).toBeGreaterThan(0);
    expect(second.getTabCount()).toBeGreaterThan(0);
  });

  it('leaves out a conversation an opening under way in another view is about to mount', async () => {
    const { first, second } = twoViews();
    await first.restoreState({ openTabs: [], activeTabId: null });
    // The opening stops before its createTab, showing the project.
    let release: () => void = () => undefined;
    jest.spyOn(first as any, 'showProjectOfConversation')
      .mockImplementationOnce(() => new Promise<void>(resolve => { release = resolve; }));

    const opening = first.openConversation('conv-a', { preferNewTab: true });
    await Promise.resolve();
    await second.restoreState(saved);
    release();
    await opening;

    expect(holding([first, second], 'conv-a')).toBe(1);
    expect(holding([first, second], 'conv-b')).toBe(1);
  });

  describe('a conversation left out for an opening under way (T-110)', () => {
    async function settle(): Promise<void> {
      for (let i = 0; i < 10; i++) await new Promise(resolve => setTimeout(resolve, 0));
    }

    function stopOpeningAtProject(manager: TabManager): { release: () => void; fail: () => void } {
      const ends = { release: () => undefined as void, fail: () => undefined as void };
      jest.spyOn(manager as any, 'showProjectOfConversation')
        .mockImplementationOnce(() => new Promise<void>((resolve, reject) => {
          ends.release = () => resolve();
          ends.fail = () => reject(new Error('could not show the project'));
        }));
      return ends;
    }

    it('brings it back here, not shown, when that opening gives no tab', async () => {
      const { first, second } = twoViews();
      await first.restoreState({ openTabs: [], activeTabId: null });
      const stopped = stopOpeningAtProject(first);

      const opening = first.openConversation('conv-a', { preferNewTab: true }).catch(() => undefined);
      await Promise.resolve();
      await second.restoreState(saved);
      const shown = second.getActiveTabId();
      stopped.fail();
      await opening;
      await settle();

      expect(holding([first, second], 'conv-a')).toBe(1);
      expect(second.getAllTabs().map(tab => tab.conversationId)).toEqual(['conv-a', 'conv-b']);
      expect(second.getActiveTabId()).toBe(shown);
    });

    it('says a tab is there once it is brought back, to a delivery waiting for that opening (T-116)', async () => {
      const { first, second } = twoViews();
      await first.restoreState({ openTabs: [], activeTabId: null });
      const stopped = stopOpeningAtProject(first);

      const opening = first.openConversation('conv-a', { preferNewTab: true }).catch(() => undefined);
      await Promise.resolve();
      await second.restoreState(saved);
      const ended = first.whenOpeningEnds('conv-a');
      stopped.fail();
      await opening;
      await settle();

      await expect(ended).resolves.toBe(true);
      expect(holding([first, second], 'conv-a')).toBe(1);
    });

    it('says a tab is there when the opening ends before the restore has finished (T-116)', async () => {
      const { first, second } = twoViews();
      await first.restoreState({ openTabs: [], activeTabId: null });
      const stopped = stopOpeningAtProject(first);
      const plugin = (first as any).plugin;

      const opening = first.openConversation('conv-a', { preferNewTab: true }).catch(() => undefined);
      await Promise.resolve();
      // conv-b is still being read when the opening of conv-a fails.
      let readB: () => void = () => undefined;
      plugin.getConversationById.mockImplementationOnce((id: string) => new Promise(resolve => {
        readB = () => resolve({ id, messages: [] });
      }));
      const restoring = second.restoreState(saved);
      await settle();
      const ended = first.whenOpeningEnds('conv-a');
      stopped.fail();
      await opening;
      await settle();
      readB();
      await restoring;
      await settle();

      await expect(ended).resolves.toBe(true);
      expect(holding([first, second], 'conv-a')).toBe(1);
    });

    it('waits for a restore still reading a tab saved before it, and says a tab is there once that brings it back (T-120)', async () => {
      const { first, second } = twoViews();
      await first.restoreState({ openTabs: [], activeTabId: null });
      const stopped = stopOpeningAtProject(first);
      const plugin = (first as any).plugin;
      const bFirst: PersistedTabManagerState = {
        openTabs: [
          { tabId: 'tab-b', conversationId: 'conv-b' },
          { tabId: 'tab-a', conversationId: 'conv-a' },
        ],
        activeTabId: 'tab-b',
      };

      const opening = first.openConversation('conv-a', { preferNewTab: true }).catch(() => undefined);
      await Promise.resolve();
      // conv-b, saved before conv-a, is still being read when the opening of conv-a fails:
      // the restore has not reached conv-a yet.
      let readB: () => void = () => undefined;
      plugin.getConversationById.mockImplementationOnce((id: string) => new Promise(resolve => {
        readB = () => resolve({ id, messages: [] });
      }));
      const restoring = second.restoreState(bFirst);
      await settle();
      const ended = first.whenOpeningEnds('conv-a');
      let said: boolean | null = null;
      void ended.then(value => { said = value; });
      stopped.fail();
      await opening;
      await settle();

      expect(said).toBeNull();
      readB();
      await restoring;
      await settle();

      await expect(ended).resolves.toBe(true);
      expect(holding([first, second], 'conv-a')).toBe(1);
    });

    it('lets go of what a restore was to bring back when it throws, or its view closed before it reached them (T-120)', async () => {
      const { first, second } = twoViews();
      await first.restoreState({ openTabs: [], activeTabId: null });
      const plugin = (first as any).plugin;
      const bFirst: PersistedTabManagerState = {
        openTabs: [
          { tabId: 'tab-b', conversationId: 'conv-b' },
          { tabId: 'tab-a', conversationId: 'conv-a' },
        ],
        activeTabId: 'tab-b',
      };

      let readB: () => void = () => undefined;
      plugin.getConversationById.mockImplementationOnce((id: string) => new Promise(resolve => {
        readB = () => resolve({ id, messages: [] });
      }));
      const restoring = second.restoreState(bFirst);
      await settle();
      const ended = first.whenOpeningEnds('conv-a');
      void second.destroy();
      readB();
      await restoring;
      await settle();

      await expect(ended).resolves.toBe(false);
      expect(holding([first, second], 'conv-a')).toBe(0);
    });

    it('says no tab when the restore gives up on it because its view closed (T-116)', async () => {
      const { first, second } = twoViews();
      await first.restoreState({ openTabs: [], activeTabId: null });
      const stopped = stopOpeningAtProject(first);

      const opening = first.openConversation('conv-a', { preferNewTab: true }).catch(() => undefined);
      await Promise.resolve();
      await second.restoreState(saved);
      const ended = first.whenOpeningEnds('conv-a');
      void second.destroy();
      stopped.fail();
      await opening;
      await settle();

      await expect(ended).resolves.toBe(false);
      expect(holding([first, second], 'conv-a')).toBe(0);
    });

    it('brings it back here when the opener had no tab to open it in', async () => {
      const { first, second } = twoViews();
      const stopped = stopOpeningAtProject(first);

      // No preferNewTab and no tab in the first view: the opening ends with no tab.
      const opening = first.openConversation('conv-a');
      await Promise.resolve();
      await second.restoreState(saved);
      stopped.release();
      await opening;
      await settle();

      expect(holding([first, second], 'conv-a')).toBe(1);
      expect(second.getAllTabs().map(tab => tab.conversationId)).toContain('conv-a');
    });

    it('does not bring it back when that opening gives its tab', async () => {
      const { first, second } = twoViews();
      await first.restoreState({ openTabs: [], activeTabId: null });
      const stopped = stopOpeningAtProject(first);

      const opening = first.openConversation('conv-a', { preferNewTab: true });
      await Promise.resolve();
      await second.restoreState(saved);
      stopped.release();
      await opening;
      await settle();

      expect(holding([first, second], 'conv-a')).toBe(1);
      expect(first.getAllTabs().map(tab => tab.conversationId)).toContain('conv-a');
      expect(second.getAllTabs().map(tab => tab.conversationId)).not.toContain('conv-a');
    });

    it('records it apart from a conversation another view holds', async () => {
      const { first, second } = twoViews();
      const plugin = (first as any).plugin;
      plugin.recordDebugLog = jest.fn();
      await first.restoreState({ openTabs: [{ tabId: 'tab-b', conversationId: 'conv-b' }], activeTabId: 'tab-b' });
      const stopped = stopOpeningAtProject(first);

      const opening = first.openConversation('conv-a', { preferNewTab: true });
      await Promise.resolve();
      await second.restoreState(saved);
      stopped.release();
      await opening;

      const reasons = plugin.recordDebugLog.mock.calls
        .map(([entry]: any[]) => entry)
        .filter((entry: any) => entry.event === 'tab.skipped')
        .map((entry: any) => [entry.data.tabIndex, entry.data.reason]);
      expect(reasons).toEqual([[0, 'opening_under_way'], [1, 'open_in_another_view']]);
    });
  });

  it('still restores a conversation whose tab in another view has closed', async () => {
    const { first, second } = twoViews();
    await first.restoreState(saved);
    await first.closeTab('tab-b', true);

    await second.restoreState(saved);

    expect(holding([first, second], 'conv-b')).toBe(1);
    expect(second.getAllTabs().map(tab => tab.conversationId)).toEqual(['conv-b']);
  });

  describe('opening a conversation from the history', () => {
    it('does not open it a second time while another view is still mounting it', async () => {
      const { first, second } = twoViews();
      await second.restoreState({ openTabs: [], activeTabId: null });

      // The first view is opening conv-a now (a restore, or an inbox answer resuming it).
      const mounting = first.createTab('conv-a', 'tab-a', { activate: false });
      await second.openConversation('conv-a', { preferNewTab: true });
      await mounting;

      expect(holding([first, second], 'conv-a')).toBe(1);
      expect(first.getAllTabs().map(tab => tab.id)).toContain('tab-a');
      expect(second.getAllTabs().some(tab => tab.conversationId === 'conv-a')).toBe(false);
    });

    it('shows the other view and its tab once the mounting there ends', async () => {
      const { first, second } = twoViews();
      await first.restoreState({ openTabs: [], activeTabId: null });
      await second.restoreState({ openTabs: [], activeTabId: null });
      const plugin = (first as any).plugin;

      const mounting = first.createTab('conv-a', 'tab-a', { activate: false });
      await second.openConversation('conv-a', { preferNewTab: true });
      await mounting;

      expect(plugin.app.workspace.revealLeaf).toHaveBeenCalledWith({ id: 'leaf-1' });
      expect(first.getActiveTabId()).toBe('tab-a');
    });

    it('does not open it a second time while this view is still mounting it', async () => {
      const { first, second } = twoViews();
      await first.restoreState({ openTabs: [], activeTabId: null });

      const mounting = first.createTab('conv-a', 'tab-a', { activate: false });
      await first.openConversation('conv-a', { preferNewTab: true });
      await mounting;

      expect(holding([first, second], 'conv-a')).toBe(1);
      expect(first.getActiveTabId()).toBe('tab-a');
    });

    it('finds a tab in another view by the conversation its chat state holds', async () => {
      const { first, second } = twoViews();
      await first.restoreState({ openTabs: [], activeTabId: null });
      await second.restoreState({ openTabs: [], activeTabId: null });
      const plugin = (first as any).plugin;
      // Bound to conv-z, before the tab's own id was brought in line with it.
      const other = second.getAllTabs()[0];
      other.state.currentConversationId = 'conv-z';
      const created = mockCreateTab.mock.calls.length;

      await first.openConversation('conv-z', { preferNewTab: true });

      expect(mockCreateTab).toHaveBeenCalledTimes(created);
      expect(plugin.app.workspace.revealLeaf).toHaveBeenCalledWith({ id: 'leaf-2' });
      expect(second.getActiveTabId()).toBe(other.id);
    });

    it('opens one tab when the same view opens it twice at once', async () => {
      const { first, second } = twoViews();
      await first.restoreState({ openTabs: [], activeTabId: null });
      await second.restoreState({ openTabs: [], activeTabId: null });

      await Promise.all([
        first.openConversation('conv-a', { preferNewTab: true }),
        first.openConversation('conv-a', { preferNewTab: true }),
      ]);

      expect(holding([first, second], 'conv-a')).toBe(1);
      const tab = first.getAllTabs().find(candidate => candidate.conversationId === 'conv-a');
      expect(first.getActiveTabId()).toBe(tab?.id);
    });

    it('opens one tab when two views open it at once', async () => {
      const { first, second } = twoViews();
      await first.restoreState({ openTabs: [], activeTabId: null });
      await second.restoreState({ openTabs: [], activeTabId: null });

      await Promise.all([
        first.openConversation('conv-a', { preferNewTab: true }),
        second.openConversation('conv-a', { preferNewTab: true }),
      ]);

      expect(holding([first, second], 'conv-a')).toBe(1);
    });

    it('opens it anew when the mounting in another view fails', async () => {
      const { first, second } = twoViews();
      await second.restoreState({ openTabs: [], activeTabId: null });
      const plugin = (first as any).plugin;
      plugin.getConversationById.mockImplementationOnce(async () => {
        await Promise.resolve();
        throw new Error('read failed');
      });

      const mounting = first.createTab('conv-a', 'tab-a', { activate: false });
      await expect(second.openConversation('conv-a', { preferNewTab: true })).resolves.toBeUndefined();
      await expect(mounting).rejects.toThrow('read failed');

      expect(holding([first, second], 'conv-a')).toBe(1);
      expect(second.getAllTabs().some(tab => tab.conversationId === 'conv-a')).toBe(true);
    });

    it('shows the tab of an earlier mounting when a later one of the same conversation fails', async () => {
      const { first, second } = twoViews();
      await second.restoreState({ openTabs: [], activeTabId: null });
      const plugin = (first as any).plugin;
      let release: () => void = () => undefined;
      plugin.getConversationById
        // The earlier reading is still going when the later one fails.
        .mockImplementationOnce((id: string) => new Promise(resolve => {
          release = () => resolve({ id, messages: [] });
        }))
        .mockImplementationOnce(async () => {
          await Promise.resolve();
          throw new Error('read failed');
        });

      const earlier = first.createTab('conv-a', 'tab-a', { activate: false });
      const later = first.createTab('conv-a', 'tab-b', { activate: false });
      const opening = second.openConversation('conv-a', { preferNewTab: true });
      await expect(later).rejects.toThrow('read failed');
      release();
      await opening;
      await earlier;

      expect(holding([first, second], 'conv-a')).toBe(1);
      expect(first.getActiveTabId()).toBe('tab-a');
    });

    it('waits for another view mounting it when the mounting in this view fails', async () => {
      const { first, second } = twoViews();
      const plugin = (first as any).plugin;
      let releaseFirst: () => void = () => undefined;
      let failSecond: () => void = () => undefined;
      plugin.getConversationById
        .mockImplementationOnce((id: string) => new Promise(resolve => {
          releaseFirst = () => resolve({ id, messages: [] });
        }))
        .mockImplementationOnce(() => new Promise((_resolve, reject) => {
          failSecond = () => reject(new Error('read failed'));
        }));

      // Both views are mounting conv-a (a restore, an inbox answer resuming it).
      const inFirst = first.createTab('conv-a', 'tab-a', { activate: false });
      const inSecond = second.createTab('conv-a', 'tab-b', { activate: false });
      const opening = second.openConversation('conv-a', { preferNewTab: true });
      await Promise.resolve();
      failSecond();
      await expect(inSecond).rejects.toThrow('read failed');
      // Not opened anew while the first view's mounting is still going.
      await new Promise(resolve => setTimeout(resolve, 0));
      releaseFirst();
      await opening;
      await inFirst;

      expect(holding([first, second], 'conv-a')).toBe(1);
      expect(plugin.app.workspace.revealLeaf).toHaveBeenCalledWith({ id: 'leaf-1' });
      expect(first.getActiveTabId()).toBe('tab-a');
    });

    it('opens it anew when the mountings in both views fail', async () => {
      const { first, second } = twoViews();
      const plugin = (first as any).plugin;
      plugin.getConversationById
        .mockImplementationOnce(async () => {
          await new Promise(resolve => setTimeout(resolve, 0));
          throw new Error('read failed');
        })
        .mockImplementationOnce(async () => {
          await Promise.resolve();
          throw new Error('read failed');
        });

      const inFirst = first.createTab('conv-a', 'tab-a', { activate: false });
      const inSecond = second.createTab('conv-a', 'tab-b', { activate: false });
      const opening = second.openConversation('conv-a', { preferNewTab: true });
      await expect(inSecond).rejects.toThrow('read failed');
      await expect(inFirst).rejects.toThrow('read failed');
      await opening;

      expect(holding([first, second], 'conv-a')).toBe(1);
      expect(second.getAllTabs().some(tab => tab.conversationId === 'conv-a')).toBe(true);
    });

    describe('when the mounting in another view does not return', () => {
      beforeEach(() => jest.useFakeTimers());
      afterEach(() => jest.useRealTimers());

      it('stops waiting after the limit, says so, and does not open a second tab', async () => {
        const { first, second } = twoViews();
        await second.restoreState({ openTabs: [], activeTabId: null });
        const plugin = (first as any).plugin;
        plugin.getConversationById.mockImplementationOnce(() => new Promise(() => undefined));
        (Notice as unknown as jest.Mock).mockClear();
        const created = mockCreateTab.mock.calls.length;

        void first.createTab('conv-a', 'tab-a', { activate: false });
        let opened = false;
        void second.openConversation('conv-a', { preferNewTab: true }).then(() => { opened = true; });
        await jest.advanceTimersByTimeAsync(59_000);
        expect(opened).toBe(false);
        await jest.advanceTimersByTimeAsync(1_000);

        expect(opened).toBe(true);
        expect(mockCreateTab).toHaveBeenCalledTimes(created);
        expect(Notice).toHaveBeenCalledTimes(1);
      });

      it('stops waiting for an earlier opening of it that does not return, and does not open a second tab', async () => {
        const { first, second } = twoViews();
        await first.restoreState({ openTabs: [], activeTabId: null });
        const plugin = (first as any).plugin;
        plugin.getConversationById.mockImplementationOnce(() => new Promise(() => undefined));
        (Notice as unknown as jest.Mock).mockClear();

        void first.openConversation('conv-a', { preferNewTab: true });
        await jest.advanceTimersByTimeAsync(0);
        const created = mockCreateTab.mock.calls.length;
        let opened = false;
        void second.openConversation('conv-a', { preferNewTab: true }).then(() => { opened = true; });
        await jest.advanceTimersByTimeAsync(60_000);

        expect(opened).toBe(true);
        expect(mockCreateTab).toHaveBeenCalledTimes(created);
        expect(Notice).toHaveBeenCalledTimes(1);
      });

      it('keeps the first opening the one waited for after a later caller gave up on it', async () => {
        const { first, second } = twoViews();
        await first.restoreState({ openTabs: [], activeTabId: null });
        await second.restoreState({ openTabs: [], activeTabId: null });
        // The first opening stops before its createTab, showing the project.
        let release: () => void = () => undefined;
        jest.spyOn(first as any, 'showProjectOfConversation')
          .mockImplementationOnce(() => new Promise<void>(resolve => { release = resolve; }));
        (Notice as unknown as jest.Mock).mockClear();
        const created = mockCreateTab.mock.calls.length;

        const opening = first.openConversation('conv-a', { preferNewTab: true });
        await jest.advanceTimersByTimeAsync(0);
        let gaveUp = false;
        void second.openConversation('conv-a', { preferNewTab: true }).then(() => { gaveUp = true; });
        await jest.advanceTimersByTimeAsync(60_000);
        expect(gaveUp).toBe(true);
        expect(Notice).toHaveBeenCalledTimes(1);

        let third = false;
        const later = second.openConversation('conv-a', { preferNewTab: true }).then(() => { third = true; });
        await jest.advanceTimersByTimeAsync(1_000);
        expect(third).toBe(false);
        expect(mockCreateTab).toHaveBeenCalledTimes(created);

        release();
        await jest.advanceTimersByTimeAsync(0);
        await opening;
        await later;

        expect(mockCreateTab).toHaveBeenCalledTimes(created + 1);
        expect(holding([first, second], 'conv-a')).toBe(1);
      });

      it('says it is still opening to each click that gives up apart from the others', async () => {
        const { first, second } = twoViews();
        await second.restoreState({ openTabs: [], activeTabId: null });
        const plugin = (first as any).plugin;
        plugin.getConversationById.mockImplementationOnce(() => new Promise(() => undefined));
        (Notice as unknown as jest.Mock).mockClear();

        void first.createTab('conv-a', 'tab-a', { activate: false });
        let gaveUp = 0;
        void second.openConversation('conv-a', { preferNewTab: true }).then(() => { gaveUp += 1; });
        await jest.advanceTimersByTimeAsync(20_000);
        // A second click while the first still waits.
        void second.openConversation('conv-a', { preferNewTab: true }).then(() => { gaveUp += 1; });
        await jest.advanceTimersByTimeAsync(40_000);
        expect(gaveUp).toBe(1);
        expect(Notice).toHaveBeenCalledTimes(1);
        await jest.advanceTimersByTimeAsync(20_000);

        expect(gaveUp).toBe(2);
        expect(Notice).toHaveBeenCalledTimes(2);
      });

      it('says once that it is still opening when the opening and a caller waiting for it both give up', async () => {
        const { first, second } = twoViews();
        await second.restoreState({ openTabs: [], activeTabId: null });
        const plugin = (first as any).plugin;
        plugin.getConversationById.mockImplementationOnce(() => new Promise(() => undefined));
        (Notice as unknown as jest.Mock).mockClear();

        // A mounting in the first view never returns; the second view opens it
        // (waiting for that mounting) and opens it again (waiting for the opening).
        void first.createTab('conv-a', 'tab-a', { activate: false });
        void second.openConversation('conv-a', { preferNewTab: true });
        await jest.advanceTimersByTimeAsync(1_000);
        let waited = false;
        void second.openConversation('conv-a', { preferNewTab: true }).then(() => { waited = true; });
        await jest.advanceTimersByTimeAsync(130_000);

        expect(waited).toBe(true);
        expect(Notice).toHaveBeenCalledTimes(1);
      });
    });
  });

  describe('an inbox answer finding its conversation (T-105)', () => {
    function deliverer(views: any[]): any {
      return new InboxDeliverer({
        inbox: null,
        getAllViews: () => views,
        findConversationAcrossViews: () => null,
        getConversationById: async (id: string) => ({ messages: [], id }),
        getHistoryHydration: () => undefined,
        activateView: async () => undefined,
        whenChatViewsReady: async () => undefined,
        loadChatViews: async () => undefined,
        isProviderEnabled: () => true,
      });
    }

    function setup() {
      const made = twoViews();
      const views = (made.first as any).plugin.getAllViews();
      return { ...made, inbox: deliverer(views) };
    }

    it('opens one tab when it comes while an opening of it is under way (P10)', async () => {
      const { first, second, inbox } = setup();
      await first.restoreState({ openTabs: [], activeTabId: null });
      await second.restoreState({ openTabs: [], activeTabId: null });
      // The opening stops before its createTab, showing the project.
      let release: () => void = () => undefined;
      jest.spyOn(first as any, 'showProjectOfConversation')
        .mockImplementationOnce(() => new Promise<void>(resolve => { release = resolve; }));

      const opening = first.openConversation('conv-a', { preferNewTab: true });
      await Promise.resolve();
      const located = inbox.locateTab('conv-a');
      await new Promise(resolve => setTimeout(resolve, 0));
      release();
      await opening;
      const tab = await located;

      expect(holding([first, second], 'conv-a')).toBe(1);
      expect(tab?.conversationId).toBe('conv-a');
    });

    it('takes the tab another view is mounting, and opens no other', async () => {
      const { first, second, inbox } = setup();
      await second.restoreState({ openTabs: [], activeTabId: null });
      const plugin = (first as any).plugin;
      let release: () => void = () => undefined;
      plugin.getConversationById.mockImplementationOnce((id: string) => new Promise(resolve => {
        release = () => resolve({ id, messages: [] });
      }));

      const mounting = first.createTab('conv-a', 'tab-a', { activate: false });
      const located = inbox.locateTab('conv-a');
      await new Promise(resolve => setTimeout(resolve, 0));
      release();
      await mounting;
      const tab = await located;

      expect(holding([first, second], 'conv-a')).toBe(1);
      expect(tab?.id).toBe('tab-a');
    });

    it('does not show or switch to the tab it opens', async () => {
      const { first, second, inbox } = setup();
      await first.restoreState({ openTabs: [], activeTabId: null });
      await second.restoreState({ openTabs: [], activeTabId: null });
      const active = first.getActiveTabId();

      const tab = await inbox.locateTab('conv-a');

      expect(tab?.conversationId).toBe('conv-a');
      expect(first.getActiveTabId()).toBe(active);
      expect(holding([first, second], 'conv-a')).toBe(1);
    });

    it('lets a click that comes while the answer opens it show that tab', async () => {
      const { first, second, inbox } = setup();
      await first.restoreState({ openTabs: [], activeTabId: null });
      await second.restoreState({ openTabs: [], activeTabId: null });
      const plugin = (first as any).plugin;
      let release: () => void = () => undefined;
      plugin.getConversationById.mockImplementationOnce((id: string) => new Promise(resolve => {
        release = () => resolve({ id, messages: [] });
      }));

      const located = inbox.locateTab('conv-a');
      await new Promise(resolve => setTimeout(resolve, 0));
      const opening = second.openConversation('conv-a', { preferNewTab: true });
      await new Promise(resolve => setTimeout(resolve, 0));
      release();
      const tab = await located;
      await opening;

      expect(holding([first, second], 'conv-a')).toBe(1);
      expect(tab?.conversationId).toBe('conv-a');
    });

    describe('when the opening under way does not end', () => {
      beforeEach(() => jest.useFakeTimers());
      afterEach(() => jest.useRealTimers());

      it('gives up after the limit, opening no second tab', async () => {
        const { first, second, inbox } = setup();
        await second.restoreState({ openTabs: [], activeTabId: null });
        const plugin = (first as any).plugin;
        plugin.getConversationById.mockImplementationOnce(() => new Promise(() => undefined));
        const created = mockCreateTab.mock.calls.length;

        void first.createTab('conv-a', 'tab-a', { activate: false });
        let located: unknown = 'waiting';
        void inbox.locateTab('conv-a').then((tab: unknown) => { located = tab; });
        await jest.advanceTimersByTimeAsync(59_000);
        expect(located).toBe('waiting');
        await jest.advanceTimersByTimeAsync(1_000);

        expect(located).toBeNull();
        expect(mockCreateTab).toHaveBeenCalledTimes(created);
      });

      it('says when the mounting it gave up on has given its tab (T-109)', async () => {
        const { first, second, inbox } = setup();
        await second.restoreState({ openTabs: [], activeTabId: null });
        const plugin = (first as any).plugin;
        let release: () => void = () => undefined;
        plugin.getConversationById.mockImplementationOnce((id: string) => new Promise(resolve => {
          release = () => resolve({ id, messages: [] });
        }));

        const mounting = first.createTab('conv-a', 'tab-a', { activate: false });
        const located = inbox.locateTab('conv-a');
        await jest.advanceTimersByTimeAsync(60_000);
        await expect(located).resolves.toBeNull();

        let ended: unknown = 'waiting';
        void second.whenOpeningEnds('conv-a').then((opened: boolean) => { ended = opened; });
        await jest.advanceTimersByTimeAsync(120_000);
        expect(ended).toBe('waiting');
        release();
        await mounting;
        await jest.advanceTimersByTimeAsync(0);

        expect(ended).toBe(true);
        expect(holding([first, second], 'conv-a')).toBe(1);
      });

      it('says no tab when the mounting it gave up on failed (T-109)', async () => {
        const { first, second, inbox } = setup();
        await second.restoreState({ openTabs: [], activeTabId: null });
        const plugin = (first as any).plugin;
        let fail: () => void = () => undefined;
        plugin.getConversationById.mockImplementationOnce(() => new Promise((_resolve, reject) => {
          fail = () => reject(new Error('unreadable'));
        }));

        const mounting = first.createTab('conv-a', 'tab-a', { activate: false }).catch(() => null);
        const located = inbox.locateTab('conv-a');
        await jest.advanceTimersByTimeAsync(60_000);
        await expect(located).resolves.toBeNull();

        const ended = second.whenOpeningEnds('conv-a');
        fail();
        await mounting;
        await jest.advanceTimersByTimeAsync(0);

        expect(holding([first, second], 'conv-a')).toBe(0);
        await expect(ended).resolves.toBe(false);
      });
    });

    it('waits for an opening under way, and says whether it gave a tab (T-109)', async () => {
      const { first, second } = setup();
      await first.restoreState({ openTabs: [], activeTabId: null });
      await second.restoreState({ openTabs: [], activeTabId: null });
      let release: () => void = () => undefined;
      jest.spyOn(first as any, 'showProjectOfConversation')
        .mockImplementationOnce(() => new Promise<void>(resolve => { release = resolve; }));

      const opening = first.openConversation('conv-a', { preferNewTab: true });
      await Promise.resolve();
      let ended: unknown = 'waiting';
      const watching = second.whenOpeningEnds('conv-a').then((opened: boolean) => { ended = opened; });
      await new Promise(resolve => setTimeout(resolve, 0));
      expect(ended).toBe('waiting');
      release();
      await opening;
      await watching;

      expect(ended).toBe(true);
      await expect(second.whenOpeningEnds('conv-b')).resolves.toBe(false);
    });
  });
});

describe('TabManager - bringing back closed tabs in two views', () => {
  function twoViews() {
    jest.clearAllMocks();
    mockCreateTab.mockImplementation((opts: any) => createMockTabData({
      id: opts.tabId ?? `blank-${Math.random()}`,
      conversationId: opts.conversation?.id ?? null,
    }));
    const views: any[] = [];
    const plugin = createMockPlugin({
      getConversationById: jest.fn(async (id: string) => {
        await Promise.resolve();
        return { id, messages: [] };
      }),
      getAllViews: () => views,
    });
    const make = (leafId: string): TabManager => {
      const view: any = { leaf: { id: leafId }, getTabManager: () => manager };
      const manager: TabManager = new TabManager(plugin, createMockMcpManager(), createMockEl(), view);
      views.push(view);
      return manager;
    };
    return { plugin, first: make('leaf-1'), second: make('leaf-2') };
  }

  function holding(managers: TabManager[], conversationId: string): number {
    return managers.flatMap(manager => manager.getAllTabs())
      .filter(tab => tab.conversationId === conversationId).length;
  }

  function closed(tabId: string, conversationId: string | null): ClosedTabSnapshot {
    return {
      tabId,
      index: 0,
      title: 'Closed',
      wasActive: false,
      conversationId,
      draftModel: null,
      draftSettings: null,
      titleOverride: null,
      orchestratorMode: false,
      projectId: null,
      inputValue: '',
    };
  }

  it('does not bring back a conversation another view has opened since', async () => {
    const { first, second } = twoViews();
    await second.openConversation('conv-a', { preferNewTab: true });

    const restored = await first.restoreClosedTabs([closed('tab-a', 'conv-a'), closed('tab-n', null)]);

    expect(holding([first, second], 'conv-a')).toBe(1);
    expect(restored.map(tab => tab.id)).toEqual(['tab-n']);
  });

  it('does not bring back a conversation another view is still mounting', async () => {
    const { first, second } = twoViews();

    const mounting = second.createTab('conv-a', 'tab-x', { activate: false });
    const restored = await first.restoreClosedTabs([closed('tab-a', 'conv-a')]);
    await mounting;

    expect(holding([first, second], 'conv-a')).toBe(1);
    expect(restored).toEqual([]);
  });

  it('waits for an opening of the conversation under way, and does not open it a second time', async () => {
    const { first, second } = twoViews();
    // The opening stops before its createTab, showing the project.
    let release: () => void = () => undefined;
    jest.spyOn(second as any, 'showProjectOfConversation')
      .mockImplementationOnce(() => new Promise<void>(resolve => { release = resolve; }));

    const opening = second.openConversation('conv-a', { preferNewTab: true });
    await Promise.resolve();
    const restoring = first.restoreClosedTabs([closed('tab-a', 'conv-a')]);
    await new Promise(resolve => setTimeout(resolve, 0));
    release();
    await opening;
    const restored = await restoring;

    expect(holding([first, second], 'conv-a')).toBe(1);
    expect(restored).toEqual([]);
  });

  it('has an opening begun while it brings a conversation back show that tab', async () => {
    const { first, second } = twoViews();

    const restoring = first.restoreClosedTabs([closed('tab-a', 'conv-a')]);
    const opening = second.openConversation('conv-a', { preferNewTab: true });
    const restored = await restoring;
    await opening;

    expect(holding([first, second], 'conv-a')).toBe(1);
    expect(restored.map(tab => tab.id)).toEqual(['tab-a']);
    expect(first.getActiveTabId()).toBe('tab-a');
  });

  it('shows the tab another view holds, rather than saying nothing (T-110)', async () => {
    const { plugin, first, second } = twoViews();
    await second.openConversation('conv-a', { preferNewTab: true });
    const held = second.getAllTabs().find(tab => tab.conversationId === 'conv-a')!;
    await second.createTab(null, 'tab-other', { activate: true });
    expect(second.getActiveTabId()).toBe('tab-other');
    plugin.app.workspace.revealLeaf.mockClear();

    const restored = await first.restoreClosedTabs([closed('tab-a', 'conv-a')]);

    expect(restored).toEqual([]);
    expect(holding([first, second], 'conv-a')).toBe(1);
    expect(plugin.app.workspace.revealLeaf).toHaveBeenCalledWith({ id: 'leaf-2' });
    expect(second.getActiveTabId()).toBe(held.id);
  });

  describe('when an opening of it does not end (T-110)', () => {
    beforeEach(() => jest.useFakeTimers());
    afterEach(() => jest.useRealTimers());

    it('says it is still opening after the limit, and brings back the rest', async () => {
      const { first, second } = twoViews();
      jest.spyOn(second as any, 'showProjectOfConversation')
        .mockImplementationOnce(() => new Promise<void>(() => undefined));
      (Notice as unknown as jest.Mock).mockClear();

      void second.openConversation('conv-a', { preferNewTab: true });
      await jest.advanceTimersByTimeAsync(0);
      let restored: any[] | null = null;
      void first.restoreClosedTabs([closed('tab-a', 'conv-a'), closed('tab-n', null)])
        .then(tabs => { restored = tabs; });
      await jest.advanceTimersByTimeAsync(59_000);
      expect(restored).toBeNull();
      expect(Notice).not.toHaveBeenCalled();
      await jest.advanceTimersByTimeAsync(1_000);

      expect(restored!.map(tab => tab.id)).toEqual(['tab-n']);
      expect(Notice).toHaveBeenCalledTimes(1);
      expect(holding([first, second], 'conv-a')).toBe(0);
    });
  });

  it('still brings back a conversation no view holds', async () => {
    const { first, second } = twoViews();

    const restored = await first.restoreClosedTabs([closed('tab-a', 'conv-a')]);

    expect(holding([first, second], 'conv-a')).toBe(1);
    expect(restored.map(tab => tab.id)).toEqual(['tab-a']);
  });
});

describe('TabManager - a view closed while a tab is mounted (T-113)', () => {
  const conversations = ['conv-a', 'conv-b'];

  function setup() {
    jest.clearAllMocks();
    mockCreateTab.mockImplementation((opts: any) => createMockTabData({
      id: opts.tabId ?? `blank-${Math.random()}`,
      conversationId: opts.conversation?.id ?? null,
    }));
    const views: any[] = [];
    // Reading `stoppedId` waits until `release` is called.
    const gate = { stoppedId: null as string | null, release: () => undefined as void, reached: false };
    const plugin = createMockPlugin({
      getConversationById: jest.fn(async (id: string) => {
        await Promise.resolve();
        if (id === gate.stoppedId) {
          gate.reached = true;
          await new Promise<void>(resolve => { gate.release = () => resolve(); });
        }
        return { id, messages: [] };
      }),
      getAllViews: () => views,
    });
    const make = (leafId: string) => {
      const callbacks = { onTabCreated: jest.fn(), onTabOrderChanged: jest.fn(), onTabSwitched: jest.fn() };
      const view: any = { leaf: { id: leafId }, getTabManager: () => manager };
      const manager: TabManager = new TabManager(plugin, createMockMcpManager(), createMockEl(), view, callbacks);
      views.push(view);
      return { manager, view, callbacks };
    };
    const close = async (made: { manager: TabManager; view: any }) => {
      views.splice(views.indexOf(made.view), 1);
      await made.manager.destroy();
    };
    return { plugin, gate, make, close };
  }

  async function settle(): Promise<void> {
    for (let i = 0; i < 10; i++) await new Promise(resolve => setTimeout(resolve, 0));
  }

  function mountedFor(conversationId: string): number {
    return mockCreateTab.mock.calls.filter(([opts]) => opts.conversation?.id === conversationId).length;
  }

  /** Closes the view while its mounting of `conversationId` reads it, then lets that read end. */
  async function closeWhileMounting(
    made: ReturnType<ReturnType<typeof setup>['make']>,
    gate: ReturnType<typeof setup>['gate'],
    close: ReturnType<typeof setup>['close'],
  ): Promise<{ created: number }> {
    for (let i = 0; i < 50 && !gate.reached; i++) await new Promise(resolve => setTimeout(resolve, 0));
    expect(gate.reached).toBe(true);
    await close(made);
    const created = made.callbacks.onTabCreated.mock.calls.length;
    made.callbacks.onTabOrderChanged.mockClear();
    made.callbacks.onTabSwitched.mockClear();
    // Later reads of it are not stopped.
    gate.stoppedId = null;
    gate.release();
    await settle();
    return { created };
  }

  function expectNothingLeft(made: ReturnType<ReturnType<typeof setup>['make']>, conversationId: string, created: number): void {
    expect(made.manager.getAllTabs()).toEqual([]);
    expect(made.manager.holdsConversation(conversationId)).toBe(false);
    // Not built (no controllers, no DOM), so there is nothing to tear down.
    expect(mountedFor(conversationId)).toBe(0);
    expect(made.callbacks.onTabCreated).toHaveBeenCalledTimes(created);
    expect(made.callbacks.onTabOrderChanged).not.toHaveBeenCalled();
    expect(made.callbacks.onTabSwitched).not.toHaveBeenCalled();
  }

  it('leaves no tab when it closes while a tab left out for an opening is brought back', async () => {
    const { gate, make, close } = setup();
    const first = make('leaf-1');
    const second = make('leaf-2');
    let fail: () => void = () => undefined;
    jest.spyOn(first.manager as any, 'showProjectOfConversation')
      .mockImplementationOnce(() => new Promise<void>((_resolve, reject) => {
        fail = () => reject(new Error('could not show the project'));
      }));

    const opening = first.manager.openConversation('conv-a', { preferNewTab: true }).catch(() => undefined);
    await Promise.resolve();
    await second.manager.restoreState({
      openTabs: conversations.map(id => ({ tabId: `tab-${id.slice(-1)}`, conversationId: id })),
      activeTabId: 'tab-b',
    });
    gate.stoppedId = 'conv-a';
    fail();
    await opening;

    const { created } = await closeWhileMounting(second, gate, close);

    expectNothingLeft(second, 'conv-a', created);
    // Nothing holds it unseen: opened again, it gets one tab.
    await first.manager.openConversation('conv-a', { preferNewTab: true });
    expect(first.manager.getAllTabs().filter(tab => tab.conversationId === 'conv-a')).toHaveLength(1);
  });

  it('leaves no tab when it closes while a closed tab is brought back', async () => {
    const { gate, make, close } = setup();
    const first = make('leaf-1');
    gate.stoppedId = 'conv-a';

    const restored = first.manager.restoreClosedTabs([{
      tabId: 'tab-a', index: 0, title: 'Closed', wasActive: true, conversationId: 'conv-a',
      draftModel: null, draftSettings: null, titleOverride: null, orchestratorMode: false,
      projectId: null, inputValue: '',
    }]);
    const { created } = await closeWhileMounting(first, gate, close);

    expect(await restored).toEqual([]);
    expectNothingLeft(first, 'conv-a', created);
  });

  it('leaves no tab when it closes while an inbox answer opens one', async () => {
    const { gate, make, close } = setup();
    const first = make('leaf-1');
    gate.stoppedId = 'conv-a';

    const opened = first.manager.openForInbox('conv-a');
    const { created } = await closeWhileMounting(first, gate, close);

    expect(await opened).toBeNull();
    expectNothingLeft(first, 'conv-a', created);
  });

  it('leaves no tab when it closes while a conversation is opened in a new tab', async () => {
    const { gate, make, close } = setup();
    const first = make('leaf-1');
    gate.stoppedId = 'conv-a';

    const opening = first.manager.openConversation('conv-a', { preferNewTab: true });
    const { created } = await closeWhileMounting(first, gate, close);
    await expect(opening).resolves.toBeUndefined();

    expectNothingLeft(first, 'conv-a', created);
  });

  it('leaves no tab, and makes no blank one, when it closes while restoring', async () => {
    const { gate, make, close } = setup();
    const first = make('leaf-1');
    gate.stoppedId = 'conv-a';

    const restoring = first.manager.restoreState({
      openTabs: conversations.map(id => ({ tabId: `tab-${id.slice(-1)}`, conversationId: id })),
      activeTabId: 'tab-a',
    });
    const { created } = await closeWhileMounting(first, gate, close);
    await restoring;

    expectNothingLeft(first, 'conv-a', created);
    expect(mountedFor('conv-b')).toBe(0);
    expect(mockCreateTab).not.toHaveBeenCalled();
  });

  it('brings a closed tab back here when the view holding it closes before it is shown', async () => {
    const { gate, make, close } = setup();
    const first = make('leaf-1');
    const second = make('leaf-2');
    gate.stoppedId = 'conv-a';
    const mounting = second.manager.createTab('conv-a', 'tab-a2', { activate: false });

    const restored = first.manager.restoreClosedTabs([{
      tabId: 'tab-a', index: 0, title: 'Closed', wasActive: false, conversationId: 'conv-a',
      draftModel: null, draftSettings: null, titleOverride: null, orchestratorMode: false,
      projectId: null, inputValue: 'draft',
    }]);
    await closeWhileMounting(second, gate, close);
    await mounting;

    const tabs = await restored;
    expect(tabs.map(tab => tab.id)).toEqual(['tab-a']);
    expect(first.manager.getAllTabs().map(tab => tab.conversationId)).toEqual(['conv-a']);
    expect(first.manager.getTab('tab-a')?.dom.inputEl.value).toBe('draft');
    expect(second.manager.getAllTabs()).toEqual([]);
  });

  it('brings a closed tab back here when the mounting in the view holding it fails', async () => {
    const { plugin, make } = setup();
    const first = make('leaf-1');
    const second = make('leaf-2');
    let fail: () => void = () => undefined;
    plugin.getConversationById.mockImplementationOnce(() => new Promise((_resolve, reject) => {
      fail = () => reject(new Error('could not read it'));
    }));
    const mounting = second.manager.createTab('conv-a', 'tab-a2', { activate: false }).catch(() => null);
    await Promise.resolve();

    const restored = first.manager.restoreClosedTabs([{
      tabId: 'tab-a', index: 0, title: 'Closed', wasActive: false, conversationId: 'conv-a',
      draftModel: null, draftSettings: null, titleOverride: null, orchestratorMode: false,
      projectId: null, inputValue: '',
    }]);
    await settle();
    fail();
    await mounting;

    expect((await restored).map(tab => tab.id)).toEqual(['tab-a']);
    expect(first.manager.getAllTabs().map(tab => tab.conversationId)).toEqual(['conv-a']);
    expect(second.manager.getAllTabs()).toEqual([]);
  });
});

describe('TabManager - Broadcast', () => {
  let manager: TabManager;

  beforeEach(async () => {
    manager = createManager({
      tabFactory: (n) => createMockTabData({
        id: `tab-${n}`,
        service: { someMethod: jest.fn() },
        serviceInitialized: true,
      }),
    });
    await manager.createTab();
    await manager.createTab();
  });

  describe('broadcastToAllTabs', () => {
    it('should call function on all initialized services', async () => {
      const broadcastFn = jest.fn().mockResolvedValue(undefined);

      await manager.broadcastToAllTabs(broadcastFn);

      expect(broadcastFn).toHaveBeenCalledTimes(2);
    });

    it('should handle errors in broadcast gracefully', async () => {
      const broadcastFn = jest.fn()
        .mockResolvedValueOnce(undefined)
        .mockRejectedValueOnce(new Error('Broadcast failed'));

      // Should not throw
      await expect(manager.broadcastToAllTabs(broadcastFn)).resolves.not.toThrow();
    });

    it('should skip tabs without initialized services', async () => {
      // Create tab without initialized service
      mockCreateTab.mockReturnValueOnce(
        createMockTabData({ service: null, serviceInitialized: false })
      );
      await manager.createTab();

      const broadcastFn = jest.fn().mockResolvedValue(undefined);
      await manager.broadcastToAllTabs(broadcastFn);

      // Should only be called for the 2 initialized tabs, not the 3rd
      expect(broadcastFn).toHaveBeenCalledTimes(2);
    });
  });

  describe('broadcastToProviderTabs', () => {
    it('should only call initialized runtimes for the requested provider', async () => {
      manager = createManager({
        tabFactory: (n) => createMockTabData({
          id: `tab-${n}`,
          providerId: n === 1 ? 'claude' : 'opencode',
          service: {
            providerId: n === 1 ? 'claude' : 'opencode',
          },
          serviceInitialized: true,
        }),
      });
      await manager.createTab();
      await manager.createTab();

      const broadcastFn = jest.fn().mockResolvedValue(undefined);
      await manager.broadcastToProviderTabs('opencode', broadcastFn);

      expect(broadcastFn).toHaveBeenCalledTimes(1);
      expect(broadcastFn).toHaveBeenCalledWith(expect.objectContaining({ providerId: 'opencode' }));
    });
  });
});

describe('TabManager - SDK Commands', () => {
  beforeEach(() => {
    mockGetCapabilities.mockReset();
    mockGetCapabilities.mockReturnValue({
      providerId: 'claude',
      supportsPersistentRuntime: true,
      supportsNativeHistory: true,
      supportsPlanMode: true,
      supportsRewind: true,
      supportsFork: true,
      supportsProviderCommands: true,
      reasoningControl: 'effort',
    });
  });

  it('should return commands from the target tab runtime when it is ready', async () => {
    const supportedCommands = [{ id: 'sdk:commit', name: 'commit', content: '' }];
    const readyService = {
      providerId: 'claude',
      isReady: jest.fn().mockReturnValue(true),
      getSupportedCommands: jest.fn().mockResolvedValue(supportedCommands),
    };
    const manager = createManager({
      tabFactory: () => createMockTabData({
        id: 'tab-ready',
        providerId: 'claude',
        service: readyService,
      }),
    });

    const tab = await manager.createTab();

    await expect(manager.getSdkCommands(tab!.id)).resolves.toEqual(supportedCommands);
    expect(readyService.getSupportedCommands).toHaveBeenCalledTimes(1);
  });

  it('should reuse commands from another ready tab with the same provider', async () => {
    const supportedCommands = [{ id: 'sdk:commit', name: 'commit', content: '' }];
    const readyClaudeService = {
      providerId: 'claude',
      isReady: jest.fn().mockReturnValue(true),
      getSupportedCommands: jest.fn().mockResolvedValue(supportedCommands),
    };
    const manager = createManager({
      tabFactory: (n) => createMockTabData({
        id: `tab-${n}`,
        providerId: 'claude',
        service: n === 1 ? readyClaudeService : null,
      }),
    });

    await manager.createTab();
    const lazyClaudeTab = await manager.createTab();

    await expect(manager.getSdkCommands(lazyClaudeTab!.id)).resolves.toEqual(supportedCommands);
    expect(readyClaudeService.getSupportedCommands).toHaveBeenCalledTimes(1);
  });

  it('should not leak commands across providers', async () => {
    const claudeCommands = [{ id: 'sdk:commit', name: 'commit', content: '' }];
    const readyClaudeService = {
      providerId: 'claude',
      isReady: jest.fn().mockReturnValue(true),
      getSupportedCommands: jest.fn().mockResolvedValue(claudeCommands),
    };
    const manager = createManager({
      tabFactory: (n) => createMockTabData({
        id: `tab-${n}`,
        providerId: n === 2 ? 'codex' : 'claude',
        service: n === 1 ? readyClaudeService : null,
      }),
    });

    await manager.createTab();
    const codexTab = await manager.createTab();
    mockGetCapabilities.mockImplementation((providerId: string) => ({
      providerId,
      supportsPersistentRuntime: true,
      supportsNativeHistory: true,
      supportsPlanMode: providerId === 'claude',
      supportsRewind: providerId === 'claude',
      supportsFork: providerId === 'claude',
      supportsProviderCommands: providerId === 'claude',
      reasoningControl: providerId === 'claude' ? 'effort' : 'none',
    }));

    await expect(manager.getSdkCommands(codexTab!.id)).resolves.toEqual([]);
    expect(readyClaudeService.getSupportedCommands).not.toHaveBeenCalled();
  });

  it('should resolve blank-tab SDK command provider from draftModel instead of stale providerId', async () => {
    const claudeCommands = [{ id: 'sdk:commit', name: 'commit', content: '' }];
    const readyClaudeService = {
      providerId: 'claude',
      isReady: jest.fn().mockReturnValue(true),
      getSupportedCommands: jest.fn().mockResolvedValue(claudeCommands),
    };
    const manager = createManager({
      tabFactory: (n) => createMockTabData({
        id: `tab-${n}`,
        lifecycleState: n === 2 ? 'blank' : 'bound_cold',
        draftModel: n === 2 ? DEFAULT_CODEX_PRIMARY_MODEL : null,
        providerId: 'claude',
        service: n === 1 ? readyClaudeService : null,
      }),
    });

    await manager.createTab();
    const blankCodexTab = await manager.createTab();
    mockGetCapabilities.mockImplementation((providerId: string) => ({
      providerId,
      supportsPersistentRuntime: true,
      supportsNativeHistory: true,
      supportsPlanMode: providerId === 'claude',
      supportsRewind: providerId === 'claude',
      supportsFork: providerId === 'claude',
      supportsProviderCommands: providerId === 'claude',
      reasoningControl: providerId === 'claude' ? 'effort' : 'none',
    }));

    await expect(manager.getSdkCommands(blankCodexTab!.id)).resolves.toEqual([]);
    expect(readyClaudeService.getSupportedCommands).not.toHaveBeenCalled();
  });

  it('should keep inactive blank OpenCode tabs cold when SDK commands are requested', async () => {
    const mockCatalog = {
      setRuntimeCommands: jest.fn(),
    };
    const runtimeCommandLoader = {
      isAvailable: jest.fn().mockReturnValue(true),
      loadCommands: jest.fn(),
    };

    installWorkspaceServices('opencode', {
      commandCatalog: mockCatalog as any,
      runtimeCommandLoader: runtimeCommandLoader,
    });
    mockGetCapabilities.mockImplementation((providerId: string) => ({
      providerId,
      supportsPersistentRuntime: true,
      supportsNativeHistory: true,
      supportsPlanMode: providerId === 'claude',
      supportsRewind: providerId === 'claude',
      supportsFork: providerId === 'claude',
      supportsProviderCommands: providerId === 'opencode' || providerId === 'claude',
      reasoningControl: providerId === 'opencode' ? 'effort' : 'none',
    }));
    const manager = createManager({
      plugin: createMockPlugin(),
      tabFactory: (n) => createMockTabData(
        n === 1
          ? {
            id: 'tab-claude',
            providerId: 'claude',
          }
          : {
            id: 'tab-opencode',
            providerId: 'opencode',
            draftModel: 'opencode:openai/gpt-5',
            lifecycleState: 'blank',
            ui: {
              externalContextSelector: {
                getExternalContexts: jest.fn().mockReturnValue([]),
              },
            },
          }
      ),
    });

    await manager.createTab();
    const tab = await manager.createTab(undefined, 'tab-opencode', { activate: false });

    await expect(manager.getSdkCommands(tab!.id)).resolves.toEqual([]);
    expect(mockInitializeTabService).not.toHaveBeenCalled();
    expect(mockSetupServiceCallbacks).not.toHaveBeenCalled();
    expect(runtimeCommandLoader.loadCommands).not.toHaveBeenCalled();
    expect(mockCatalog.setRuntimeCommands).toHaveBeenLastCalledWith([]);
    expect(tab!.lifecycleState).toBe('blank');
    expect(tab!.serviceInitialized).toBe(false);
  });

  it('should invalidate cached OpenCode commands when the saved session context changes', async () => {
    const firstCommands = [{ id: 'acp:review', name: 'review', content: '' }];
    const secondCommands = [{ id: 'acp:compact', name: 'compact', content: '' }];
    const mockCatalog = {
      setRuntimeCommands: jest.fn(),
    };
    const runtimeCommandLoader = {
      isAvailable: jest.fn().mockReturnValue(true),
      loadCommands: jest.fn()
        .mockResolvedValueOnce(firstCommands)
        .mockResolvedValueOnce(secondCommands),
    };

    installWorkspaceServices('opencode', {
      commandCatalog: mockCatalog as any,
      runtimeCommandLoader: runtimeCommandLoader,
    });
    mockGetCapabilities.mockImplementation((providerId: string) => ({
      providerId,
      supportsPersistentRuntime: true,
      supportsNativeHistory: true,
      supportsPlanMode: providerId === 'claude',
      supportsRewind: providerId === 'claude',
      supportsFork: providerId === 'claude',
      supportsProviderCommands: providerId === 'opencode' || providerId === 'claude',
      reasoningControl: providerId === 'opencode' ? 'effort' : 'none',
    }));
    const resetSdkSkillsCache = jest.fn();
    const plugin = createMockPlugin({
      getConversationById: jest.fn()
        .mockResolvedValueOnce({
          id: 'conv-opencode',
          messages: [{ id: 'm1' }],
          providerState: { databasePath: '/persisted/opencode.db' },
          sessionId: 'session-1',
        })
        .mockResolvedValueOnce({
          id: 'conv-opencode',
          messages: [{ id: 'm1' }],
          providerState: { databasePath: '/persisted/opencode.db' },
          sessionId: 'session-1',
        })
        .mockResolvedValueOnce({
          id: 'conv-opencode',
          messages: [{ id: 'm1' }],
          providerState: { databasePath: '/persisted/opencode.db' },
          sessionId: 'session-1',
        })
        .mockResolvedValueOnce({
          id: 'conv-opencode',
          messages: [{ id: 'm1' }],
          providerState: { databasePath: '/persisted/opencode.db' },
          sessionId: 'session-1',
        })
        .mockResolvedValueOnce({
          id: 'conv-opencode',
          messages: [{ id: 'm1' }],
          providerState: { databasePath: '/persisted/opencode.db' },
          sessionId: 'session-2',
        }),
    });
    const manager = createManager({
      plugin,
      tabFactory: (n) => createMockTabData(
        n === 1
          ? {
            id: 'tab-claude',
            providerId: 'claude',
          }
          : {
            id: 'tab-opencode',
            providerId: 'opencode',
            conversationId: 'conv-opencode',
            lifecycleState: 'bound_cold',
            ui: {
              externalContextSelector: {
                getExternalContexts: jest.fn().mockReturnValue([]),
              },
              slashCommandDropdown: {
                resetSdkSkillsCache,
              },
            },
          }
      ),
    });

    await manager.createTab();
    const tab = await manager.createTab('conv-opencode', 'tab-opencode', { activate: false });

    await expect(manager.getSdkCommands(tab!.id)).resolves.toEqual(firstCommands);
    await expect(manager.getSdkCommands(tab!.id)).resolves.toEqual(firstCommands);

    await expect(manager.getSdkCommands(tab!.id)).resolves.toEqual(secondCommands);
    expect(runtimeCommandLoader.loadCommands).toHaveBeenCalledTimes(2);
    expect(resetSdkSkillsCache).not.toHaveBeenCalled();
  });

  it('should prime active blank OpenCode tabs automatically', async () => {
    const supportedCommands = [{ id: 'acp:review', name: 'review', content: '' }];
    const mockCatalog = {
      setRuntimeCommands: jest.fn(),
    };
    const runtimeCommandLoader = {
      isAvailable: jest.fn().mockReturnValue(true),
      loadCommands: jest.fn().mockResolvedValue(supportedCommands),
    };

    installWorkspaceServices('opencode', {
      commandCatalog: mockCatalog as any,
      runtimeCommandLoader: runtimeCommandLoader,
    });
    mockGetCapabilities.mockImplementation((providerId: string) => ({
      providerId,
      supportsPersistentRuntime: true,
      supportsNativeHistory: true,
      supportsPlanMode: providerId === 'claude',
      supportsRewind: providerId === 'claude',
      supportsFork: providerId === 'claude',
      supportsProviderCommands: providerId === 'opencode' || providerId === 'claude',
      reasoningControl: providerId === 'opencode' ? 'effort' : 'none',
    }));
    const manager = createManager({
      plugin: createMockPlugin(),
      tabFactory: () => createMockTabData({
        id: 'tab-opencode',
        providerId: 'opencode',
        draftModel: 'opencode:openai/gpt-5',
        lifecycleState: 'blank',
        ui: {
          externalContextSelector: {
            getExternalContexts: jest.fn().mockReturnValue([]),
          },
        },
      }),
    });

    const tab = await manager.createTab();
    await waitForCall(runtimeCommandLoader.loadCommands, 'the tab to prime its commands');

    expect(runtimeCommandLoader.loadCommands).toHaveBeenCalledTimes(1);
    expect(mockCatalog.setRuntimeCommands).toHaveBeenLastCalledWith(supportedCommands);
    expect(tab!.lifecycleState).toBe('blank');
    expect(tab!.serviceInitialized).toBe(false);
  });

  it('does not prime a provider whose command discovery says it is unavailable', async () => {
    // **This was uncovered.** The availability check moved from a registry
    // accessor to the workspace slot, and replacing it with `true` broke
    // nothing — a check nothing asserts is a check that can be deleted by
    // accident. A disabled provider must not have a session opened to list
    // commands it cannot serve.
    const mockCatalog = { setRuntimeCommands: jest.fn() };
    const runtimeCommandLoader = {
      isAvailable: jest.fn().mockReturnValue(false),
      loadCommands: jest.fn().mockResolvedValue([]),
    };
    installWorkspaceServices('opencode', {
      commandCatalog: mockCatalog as any,
      runtimeCommandLoader: runtimeCommandLoader,
    });
    mockGetCapabilities.mockImplementation((providerId: string) => ({
      providerId,
      supportsPersistentRuntime: true,
      supportsNativeHistory: true,
      supportsPlanMode: false,
      supportsRewind: false,
      supportsFork: false,
      supportsProviderCommands: providerId === 'opencode',
      reasoningControl: 'none',
    }));
    const manager = createManager({
      plugin: createMockPlugin(),
      tabFactory: () => createMockTabData({
        id: 'tab-opencode',
        providerId: 'opencode',
        draftModel: 'opencode:openai/gpt-5',
        lifecycleState: 'blank',
        ui: { externalContextSelector: { getExternalContexts: jest.fn().mockReturnValue([]) } },
      }),
    });

    await manager.createTab();
    await flushMicrotasks(20);

    expect(runtimeCommandLoader.isAvailable).toHaveBeenCalled();
    expect(runtimeCommandLoader.loadCommands).not.toHaveBeenCalled();
  });

  it('should prime the active restored OpenCode conversation tab automatically', async () => {
    const supportedCommands = [{ id: 'acp:review', name: 'review', content: '' }];
    const mockCatalog = {
      setRuntimeCommands: jest.fn(),
    };
    const runtimeCommandLoader = {
      isAvailable: jest.fn().mockReturnValue(true),
      loadCommands: jest.fn().mockResolvedValue(supportedCommands),
    };

    installWorkspaceServices('opencode', {
      commandCatalog: mockCatalog as any,
      runtimeCommandLoader: runtimeCommandLoader,
    });
    mockGetCapabilities.mockImplementation((providerId: string) => ({
      providerId,
      supportsPersistentRuntime: true,
      supportsNativeHistory: true,
      supportsPlanMode: providerId === 'claude',
      supportsRewind: providerId === 'claude',
      supportsFork: providerId === 'claude',
      supportsProviderCommands: providerId === 'opencode' || providerId === 'claude',
      reasoningControl: providerId === 'opencode' ? 'effort' : 'none',
    }));
    const plugin = createMockPlugin({
      getConversationById: jest.fn().mockResolvedValue({
        id: 'conv-opencode',
        messages: [{ id: 'm1' }],
        providerState: { databasePath: '/persisted/opencode.db' },
        sessionId: 'session-1',
      }),
    });
    const manager = createManager({
      plugin,
      tabFactory: () => createMockTabData({
        id: 'tab-opencode-restored',
        providerId: 'opencode',
        conversationId: 'conv-opencode',
        lifecycleState: 'bound_cold',
        ui: {
          externalContextSelector: {
            getExternalContexts: jest.fn().mockReturnValue([]),
          },
        },
      }),
    });

    await manager.createTab('conv-opencode', 'tab-opencode-restored', { activate: false });
    await waitForCall(runtimeCommandLoader.loadCommands, 'the tab to prime its commands');

    expect(runtimeCommandLoader.loadCommands).toHaveBeenCalledTimes(1);
    expect(mockCatalog.setRuntimeCommands).toHaveBeenLastCalledWith(supportedCommands);
  });

  it('should prime the active restored pre-session OpenCode conversation tab automatically', async () => {
    const supportedCommands = [{ id: 'acp:review', name: 'review', content: '' }];
    const mockCatalog = {
      setRuntimeCommands: jest.fn(),
    };
    const runtimeCommandLoader = {
      isAvailable: jest.fn().mockReturnValue(true),
      loadCommands: jest.fn().mockResolvedValue(supportedCommands),
    };

    installWorkspaceServices('opencode', {
      commandCatalog: mockCatalog as any,
      runtimeCommandLoader: runtimeCommandLoader,
    });
    mockGetCapabilities.mockImplementation((providerId: string) => ({
      providerId,
      supportsPersistentRuntime: true,
      supportsNativeHistory: true,
      supportsPlanMode: providerId === 'claude',
      supportsRewind: providerId === 'claude',
      supportsFork: providerId === 'claude',
      supportsProviderCommands: providerId === 'opencode' || providerId === 'claude',
      reasoningControl: providerId === 'opencode' ? 'effort' : 'none',
    }));
    const plugin = createMockPlugin({
      getConversationById: jest.fn().mockResolvedValue({
        id: 'conv-opencode',
        messages: [{ id: 'm1' }],
        providerState: {},
        sessionId: null,
      }),
    });
    const manager = createManager({
      plugin,
      tabFactory: () => createMockTabData({
        id: 'tab-opencode-pre-session',
        providerId: 'opencode',
        conversationId: 'conv-opencode',
        lifecycleState: 'bound_cold',
        ui: {
          externalContextSelector: {
            getExternalContexts: jest.fn().mockReturnValue([]),
          },
        },
      }),
    });

    await manager.createTab('conv-opencode', 'tab-opencode-pre-session', { activate: false });
    await waitForCall(runtimeCommandLoader.loadCommands, 'the tab to prime its commands');

    expect(runtimeCommandLoader.loadCommands).toHaveBeenCalledTimes(1);
    expect(mockCatalog.setRuntimeCommands).toHaveBeenLastCalledWith(supportedCommands);
  });

  it('should keep inactive restored OpenCode conversation tabs cold', async () => {
    const mockCatalog = {
      setRuntimeCommands: jest.fn(),
    };
    const runtimeCommandLoader = {
      isAvailable: jest.fn().mockReturnValue(true),
      loadCommands: jest.fn(),
    };

    installWorkspaceServices('opencode', {
      commandCatalog: mockCatalog as any,
      runtimeCommandLoader: runtimeCommandLoader,
    });
    mockGetCapabilities.mockImplementation((providerId: string) => ({
      providerId,
      supportsPersistentRuntime: true,
      supportsNativeHistory: true,
      supportsPlanMode: providerId === 'claude',
      supportsRewind: providerId === 'claude',
      supportsFork: providerId === 'claude',
      supportsProviderCommands: providerId === 'opencode' || providerId === 'claude',
      reasoningControl: providerId === 'opencode' ? 'effort' : 'none',
    }));
    const plugin = createMockPlugin({
      getConversationById: jest.fn().mockResolvedValue({
        id: 'conv-opencode',
        messages: [{ id: 'm1' }],
        providerState: { databasePath: '/persisted/opencode.db' },
        sessionId: 'session-1',
      }),
    });
    const manager = createManager({
      plugin,
      tabFactory: (n) => createMockTabData({
        id: n === 1 ? 'tab-claude' : 'tab-opencode-restored',
        providerId: n === 1 ? 'claude' : 'opencode',
        conversationId: n === 1 ? 'conv-claude' : 'conv-opencode',
        lifecycleState: n === 1 ? 'bound_active' : 'bound_cold',
        ui: {
          externalContextSelector: {
            getExternalContexts: jest.fn().mockReturnValue([]),
          },
        },
      }),
    });

    await manager.createTab('conv-claude', 'tab-claude');
    runtimeCommandLoader.loadCommands.mockClear();
    mockCatalog.setRuntimeCommands.mockClear();

    await manager.createTab('conv-opencode', 'tab-opencode-restored', { activate: false });
    await flushMicrotasks();

    expect(runtimeCommandLoader.loadCommands).not.toHaveBeenCalled();
    expect(mockCatalog.setRuntimeCommands).not.toHaveBeenCalled();
  });

  it('should not borrow ready OpenCode commands from another tab session', async () => {
    const readyCommands = [{ id: 'acp:review', name: 'review', content: '' }];
    const loaderCommands = [{ id: 'acp:compact', name: 'compact', content: '' }];
    const readyService = {
      providerId: 'opencode',
      isReady: jest.fn().mockReturnValue(true),
      getSupportedCommands: jest.fn().mockResolvedValue(readyCommands),
    };
    const mockCatalog = {
      setRuntimeCommands: jest.fn(),
    };
    const runtimeCommandLoader = {
      isAvailable: jest.fn().mockReturnValue(true),
      loadCommands: jest.fn().mockResolvedValue(loaderCommands),
    };

    installWorkspaceServices('opencode', {
      commandCatalog: mockCatalog as any,
      runtimeCommandLoader: runtimeCommandLoader,
    });
    mockGetCapabilities.mockImplementation((providerId: string) => ({
      providerId,
      supportsPersistentRuntime: true,
      supportsNativeHistory: true,
      supportsPlanMode: providerId === 'claude',
      supportsRewind: providerId === 'claude',
      supportsFork: providerId === 'claude',
      supportsProviderCommands: providerId === 'opencode' || providerId === 'claude',
      reasoningControl: providerId === 'opencode' ? 'effort' : 'none',
    }));
    const plugin = createMockPlugin({
      getConversationById: jest.fn().mockResolvedValue({
        id: 'conv-opencode',
        messages: [{ id: 'm1' }],
        providerState: { databasePath: '/persisted/opencode.db' },
        sessionId: 'session-2',
      }),
    });
    const manager = createManager({
      plugin,
      tabFactory: (n) => createMockTabData({
        id: `tab-${n}`,
        providerId: 'opencode',
        conversationId: n === 2 ? 'conv-opencode' : null,
        lifecycleState: n === 2 ? 'bound_cold' : 'bound_active',
        service: n === 1 ? readyService : null,
        ui: {
          externalContextSelector: {
            getExternalContexts: jest.fn().mockReturnValue([]),
          },
        },
      }),
    });

    await manager.createTab();
    // The first tab's own priming is fire-and-forget, and reaching the command
    // catalog through the workspace takes a turn longer than the registry
    // lookup it replaces — so it is drained before the counter is cleared,
    // rather than counted as the borrow this case forbids.
    await flushMicrotasks();
    readyService.getSupportedCommands.mockClear();
    const coldTab = await manager.createTab('conv-opencode');

    await expect(manager.getSdkCommands(coldTab!.id)).resolves.toEqual(loaderCommands);
    expect(readyService.getSupportedCommands).not.toHaveBeenCalled();
    expect(runtimeCommandLoader.loadCommands).toHaveBeenCalledTimes(1);
  });

  it('should keep an active restored Claude conversation tab cold', async () => {
    installWorkspaceServices('claude', {
      commandCatalog: {
        setRuntimeCommands: jest.fn(),
      } as any,
    });
    mockGetCapabilities.mockImplementation((providerId: string) => ({
      providerId,
      supportsPersistentRuntime: true,
      supportsNativeHistory: true,
      supportsPlanMode: true,
      supportsRewind: true,
      supportsFork: true,
      supportsProviderCommands: providerId === 'claude',
      reasoningControl: 'effort',
    }));
    const plugin = createMockPlugin({
      getConversationById: jest.fn().mockResolvedValue({
        id: 'conv-claude',
        messages: [{ id: 'm1' }],
        providerState: {},
        sessionId: 'session-1',
      }),
    });
    const manager = createManager({
      plugin,
      tabFactory: () => createMockTabData({
        id: 'tab-claude-restored',
        providerId: 'claude',
        conversationId: 'conv-claude',
        lifecycleState: 'bound_cold',
        ui: {
          externalContextSelector: {
            getExternalContexts: jest.fn().mockReturnValue([]),
          },
        },
      }),
    });

    const tab = await manager.createTab('conv-claude', 'tab-claude-restored', { activate: false });
    await flushMicrotasks();

    expect(mockInitializeTabService).not.toHaveBeenCalled();
    expect(mockSetupServiceCallbacks).not.toHaveBeenCalled();
    expect(tab!.service).toBeNull();
    expect(tab!.serviceInitialized).toBe(false);
  });
});

describe('TabManager - Provider Command Catalog', () => {
  const mockCatalogEntries = [
    {
      id: 'codex-skill-analyze', providerId: 'codex', kind: 'skill',
      name: 'analyze', description: 'Analyze code', content: '',
      scope: 'vault', source: 'user', isEditable: true, isDeletable: true,
      displayPrefix: '$', insertPrefix: '$',
    },
  ];

  const mockCatalog = {
    listDropdownEntries: jest.fn().mockResolvedValue(mockCatalogEntries),
    listVaultEntries: jest.fn().mockResolvedValue(mockCatalogEntries),
    saveVaultEntry: jest.fn(),
    deleteVaultEntry: jest.fn(),
    setRuntimeCommands: jest.fn(),
    getDropdownConfig: jest.fn().mockReturnValue({
      triggerChars: ['/', '$'],
      builtInPrefix: '/',
      skillPrefix: '$',
      commandPrefix: '/',
    }),
    refresh: jest.fn(),
  };

  afterEach(() => {
    installWorkspaceServices('codex', undefined);
    installWorkspaceServices('claude', undefined);
    installWorkspaceServices('opencode', undefined);
  });

  it('should pass provider catalog config to initializeTabUI for Codex tab', async () => {
    installWorkspaceServices('codex', { commandCatalog: mockCatalog });

    const manager = createManager({
      tabFactory: () => createMockTabData({ id: 'tab-1', providerId: 'codex' }),
    });

    await manager.createTab();

    const options = mockInitializeTabUI.mock.calls[0][2];
    const catalogConfig = options.getProviderCatalogConfig();

    expect(catalogConfig).not.toBeNull();
    expect(catalogConfig.config.triggerChars).toEqual(['/', '$']);
    expect(catalogConfig.config.skillPrefix).toBe('$');
  });

  it('should provide scan-backed entries for Codex without runtime', async () => {
    installWorkspaceServices('codex', { commandCatalog: mockCatalog });

    const manager = createManager({
      tabFactory: () => createMockTabData({ id: 'tab-1', providerId: 'codex' }),
    });

    await manager.createTab();

    const options = mockInitializeTabUI.mock.calls[0][2];
    const catalogConfig = options.getProviderCatalogConfig();
    const entries = await catalogConfig.getEntries();

    expect(entries).toHaveLength(1);
    expect(entries[0].name).toBe('analyze');
    expect(entries[0].displayPrefix).toBe('$');
  });

  it('should resolve the blank-tab catalog from draftModel instead of stale providerId', async () => {
    const claudeCatalog = {
      listDropdownEntries: jest.fn().mockResolvedValue([
        {
          id: 'claude-command-test', providerId: 'claude', kind: 'command',
          name: 'claude-only', description: 'Claude command', content: '',
          scope: 'vault', source: 'user', isEditable: true, isDeletable: true,
          displayPrefix: '/', insertPrefix: '/',
        },
      ]),
      listVaultEntries: jest.fn().mockResolvedValue([]),
      saveVaultEntry: jest.fn(),
      deleteVaultEntry: jest.fn(),
      setRuntimeCommands: jest.fn(),
      getDropdownConfig: jest.fn().mockReturnValue({
        triggerChars: ['/'],
        builtInPrefix: '/',
        skillPrefix: '/',
        commandPrefix: '/',
      }),
      refresh: jest.fn(),
    };
    installWorkspaceServices('claude', { commandCatalog: claudeCatalog });
    installWorkspaceServices('codex', { commandCatalog: mockCatalog });

    const manager = createManager({
      tabFactory: () => createMockTabData({
        id: 'tab-1',
        lifecycleState: 'blank',
        draftModel: DEFAULT_CODEX_PRIMARY_MODEL,
        providerId: 'claude',
      }),
    });

    await manager.createTab();

    const options = mockInitializeTabUI.mock.calls[0][2];
    const catalogConfig = options.getProviderCatalogConfig();
    const entries = await catalogConfig.getEntries();

    expect(catalogConfig).not.toBeNull();
    expect(catalogConfig.config.skillPrefix).toBe('$');
    expect(entries).toHaveLength(1);
    expect(entries[0].providerId).toBe('codex');
    expect(mockCatalog.listDropdownEntries).toHaveBeenCalledWith({ includeBuiltIns: false });
    expect(claudeCatalog.listDropdownEntries).not.toHaveBeenCalled();
  });

  it('should refresh Claude runtime commands before listing catalog entries', async () => {
    const supportedCommands = [{ id: 'sdk:commit', name: 'commit', content: '', source: 'sdk' }];
    const readyService = {
      providerId: 'claude',
      isReady: jest.fn().mockReturnValue(true),
      getSupportedCommands: jest.fn().mockResolvedValue(supportedCommands),
    };
    const claudeCatalog = {
      listDropdownEntries: jest.fn().mockResolvedValue([]),
      listVaultEntries: jest.fn().mockResolvedValue([]),
      saveVaultEntry: jest.fn(),
      deleteVaultEntry: jest.fn(),
      setRuntimeCommands: jest.fn(),
      getDropdownConfig: jest.fn().mockReturnValue({
        triggerChars: ['/'],
        builtInPrefix: '/',
        skillPrefix: '/',
        commandPrefix: '/',
      }),
      refresh: jest.fn(),
    };
    installWorkspaceServices('claude', { commandCatalog: claudeCatalog });

    const manager = createManager({
      tabFactory: () => createMockTabData({
        id: 'tab-1',
        providerId: 'claude',
        service: readyService,
      }),
    });

    await manager.createTab();

    const options = mockInitializeTabUI.mock.calls[0][2];
    const catalogConfig = options.getProviderCatalogConfig();
    await catalogConfig.getEntries();

    expect(readyService.getSupportedCommands).toHaveBeenCalledTimes(1);
    expect(claudeCatalog.setRuntimeCommands).toHaveBeenCalledWith(supportedCommands);
    expect(claudeCatalog.listDropdownEntries).toHaveBeenCalledWith({ includeBuiltIns: false });
  });

  it('should clear Claude runtime commands when revalidation returns no commands', async () => {
    const readyService = {
      providerId: 'claude',
      isReady: jest.fn().mockReturnValue(true),
      getSupportedCommands: jest.fn().mockResolvedValue([]),
    };
    const claudeCatalog = {
      listDropdownEntries: jest.fn().mockResolvedValue([]),
      listVaultEntries: jest.fn().mockResolvedValue([]),
      saveVaultEntry: jest.fn(),
      deleteVaultEntry: jest.fn(),
      setRuntimeCommands: jest.fn(),
      getDropdownConfig: jest.fn().mockReturnValue({
        triggerChars: ['/'],
        builtInPrefix: '/',
        skillPrefix: '/',
        commandPrefix: '/',
      }),
      refresh: jest.fn(),
    };
    installWorkspaceServices('claude', { commandCatalog: claudeCatalog });

    const manager = createManager({
      tabFactory: () => createMockTabData({
        id: 'tab-1',
        providerId: 'claude',
        service: readyService,
      }),
    });

    const tab = await manager.createTab();

    await expect(manager.getSdkCommands(tab!.id)).resolves.toEqual([]);
    expect(claudeCatalog.setRuntimeCommands).toHaveBeenCalledWith([]);
  });

  it('starts blank-tab provider warmup in the background from the provider-change callback', async () => {
    const manager = createManager();
    const tab = await manager.createTab();
    const options = mockInitializeTabUI.mock.calls[0][2];

    let releaseWarmup!: () => void;
    const prewarmSpy = jest.spyOn(manager as any, 'prewarmProviderTab').mockImplementation(
      () => new Promise<void>((resolve) => {
        releaseWarmup = resolve;
      }),
    );

    let settled = false;
    const callbackPromise = Promise.resolve(options.onProviderChanged('opencode')).then(() => {
      settled = true;
    });

    await Promise.resolve();

    expect(prewarmSpy).toHaveBeenCalledWith(tab);
    await callbackPromise;
    expect(settled).toBe(true);

    releaseWarmup();
  });

  it('prewarms an active blank provider runtime without binding the tab', async () => {
        const modelSelector = {
      renderOptions: jest.fn(),
      updateDisplay: jest.fn(),
    };
    const plugin = createMockPlugin();
    const manager = createManager({
      plugin,
      tabFactory: () => createMockTabData({
        id: 'tab-1',
        draftModel: 'opencode:openai/gpt-5',
        lifecycleState: 'blank',
        providerId: 'opencode',
        ui: {
          externalContextSelector: null,
          modelSelector,
          slashCommandDropdown: null,
        },
      }),
    });

    // This row is about priming the *runtime*, which is what `runtime` declares;
    // the suite's default for OpenCode is `commands`, which primes only its
    // command discovery.
    mockWarmupModes.opencode = 'runtime';
    const tab = await manager.createTab();
    const options = mockInitializeTabUI.mock.calls[0][2];
    mockInitializeTabService.mockClear();
    mockInitializeTabService.mockImplementationOnce(async (targetTab: any) => {
      targetTab.service = {
        ensureReady: jest.fn().mockResolvedValue(true),
        isReady: jest.fn().mockReturnValue(true),
        providerId: 'opencode',
        syncConversationState: jest.fn(),
      };
      targetTab.serviceInitialized = true;
    });

    await Promise.resolve(options.onProviderChanged('opencode'));
    await flushMicrotasks();

    expect(mockInitializeTabService).toHaveBeenCalledWith(
      tab,
      plugin,
      expect.objectContaining({
        bindBlank: false,
        conversationOverride: null,
      }),
    );
    expect(modelSelector.updateDisplay).toHaveBeenCalled();
    expect(modelSelector.renderOptions).toHaveBeenCalled();
  });

  it('evicts the least recently used inactive runtime after the warm limit is exceeded', () => {
    const plugin = createMockPlugin({ recordDebugLog: jest.fn() });
    const manager = createManager({ plugin });
    const tabs = Array.from({ length: 6 }, (_, index) => {
      const runtime = {
        cleanup: jest.fn(),
        isReady: jest.fn().mockReturnValue(true),
        providerId: 'codex',
      };
      const tab = createMockTabData({
        id: `tab-${index + 1}`,
        lifecycleState: 'bound_active',
        service: runtime as any,
        serviceInitialized: true,
      });
      return { runtime, tab };
    });
    (manager as any).tabs = new Map(tabs.map(({ tab }) => [tab.id, tab]));
    (manager as any).activeTabId = 'tab-6';

    for (const { tab } of tabs) {
      (manager as any).touchWarmRuntime(tab);
    }

    expect(tabs[0].runtime.cleanup).toHaveBeenCalledTimes(1);
    expect(tabs[0].tab.service).toBeNull();
    expect(tabs[0].tab.lifecycleState).toBe('bound_cold');
    expect(tabs.slice(1).every(({ runtime }) => runtime.cleanup.mock.calls.length === 0)).toBe(true);
    expect(plugin.recordDebugLog).toHaveBeenCalledWith(expect.objectContaining({
      event: 'runtime.warm.evicted',
      scope: 'tabs.runtime',
    }));
  });

  it('returns no catalog config for a provider that declares no command dropdown', async () => {
    // **The declaration decides this now, not whether a catalog is registered.**
    // It used to be the registry lookup, which made the answer depend on
    // whether the workspace had been built — so a provider that does offer
    // commands drew no dropdown at all until it had. Antigravity declares no
    // dropdown and contributes no catalog, which is the one honest `null`.
    const manager = createManager({
      tabFactory: () => createMockTabData({ id: 'tab-1', providerId: 'antigravity' }),
    });

    await manager.createTab();

    const options = mockInitializeTabUI.mock.calls[0][2];

    expect(options.getProviderCatalogConfig()).toBeNull();
  });

  it('offers the dropdown before the provider has built a catalog', async () => {
    const manager = createManager({
      tabFactory: () => createMockTabData({ id: 'tab-1', providerId: 'claude' }),
    });

    await manager.createTab();

    const options = mockInitializeTabUI.mock.calls[0][2];
    const catalogConfig = options.getProviderCatalogConfig();

    expect(catalogConfig?.config.triggerChars).toEqual(['/']);
    // No catalog is registered, so there is nothing to list yet — which is a
    // different answer from "this provider has no commands", and the reason
    // the two questions are asked of two different things.
    await expect(catalogConfig?.getEntries()).resolves.toEqual([]);
  });
});

describe('TabManager - Cleanup', () => {
  let manager: TabManager;

  beforeEach(async () => {
    manager = createManager();
    await manager.createTab();
    await manager.createTab();
  });

  describe('destroy', () => {
    it('should destroy all tabs', async () => {
      await manager.destroy();

      expect(mockDestroyTab).toHaveBeenCalledTimes(2);
      expect(manager.getTabCount()).toBe(0);
    });

    it('should save all conversations before destroying', async () => {
      const tabs = manager.getAllTabs();
      const saveFns = tabs.map(tab => tab.controllers.conversationController?.save);

      await manager.destroy();

      saveFns.forEach(save => {
        expect(save).toHaveBeenCalled();
      });
    });

    it('should clear active tab ID', async () => {
      expect(manager.getActiveTabId()).not.toBeNull();

      await manager.destroy();

      expect(manager.getActiveTabId()).toBeNull();
    });
  });
});

describe('TabManager - Callback Wiring', () => {
  beforeEach(() => {
    jest.clearAllMocks();
  });

  describe('ChatState callbacks during tab creation', () => {
    it('should wire onStreamingChanged callback to TabManager callbacks', async () => {
      const onTabStreamingChanged = jest.fn();
      const callbacks: TabManagerCallbacks = { onTabStreamingChanged };

      let capturedCallbacks: any;
      mockCreateTab.mockImplementation((opts: any) => {
        capturedCallbacks = opts;
        return createMockTabData({ id: 'test-tab' });
      });

      const manager = new TabManager(createMockPlugin(), createMockMcpManager(), createMockEl(), createMockView(), callbacks);
      await manager.createTab();

      // Trigger the onStreamingChanged callback
      capturedCallbacks.onStreamingChanged(true);

      expect(onTabStreamingChanged).toHaveBeenCalledWith('test-tab', true);
    });

    describe('a thread whose tests are still running', () => {
      /** `withSibling`: another tab in the same project, so the thread is not the last one there. */
      async function setup({ withSibling = false } = {}) {
        let captured: any;
        mockCreateTab.mockImplementation((opts: any) => {
          if (captured) return createMockTabData({ id: 'other-tab', conversationId: 'conv-other' });
          captured = opts;
          return createMockTabData({
            id: 'qa-tab',
            conversationId: 'conv-qa',
            role: { notePath: 'Roles/QA.md', parent: { conversationId: 'conv-pm' } },
          });
        });
        const background = new Map<string, number>([['conv-qa', 1]]);
        const plugin = createMockPlugin();
        const answeringIds = new Set<string>();
        plugin.getBackgroundWork = (id: string) => ({ count: background.get(id) ?? 0, answering: answeringIds.has(id) });
        plugin.getAllViews = () => [];
        const manager = new TabManager(plugin, createMockMcpManager(), createMockEl(), createMockView(), {});
        await manager.createTab();
        if (withSibling) await manager.createTab();
        /** What the plugin does when the session reports: keep it, then tell the tabs. */
        const report = (count: number, answering = false) => {
          if (count > 0) background.set('conv-qa', count);
          else background.delete('conv-qa');
          if (answering && count > 0) answeringIds.add('conv-qa');
          else answeringIds.delete('conv-qa');
          manager.backgroundWorkChanged('conv-qa', count, answering);
        };
        return { captured, manager, background, report };
      }

      it('is listed as working in the background, and not as finished', async () => {
        const { captured, manager } = await setup();
        captured.onStreamingChanged(true);
        captured.onStreamingChanged(false);

        const [item] = manager.getThreadItems();

        expect(item).toMatchObject({ state: 'working', background: true, canClose: false });
        expect(manager.getAllTabs()[0].hasUnread).not.toBe(true);
      });

      it('is finished once the work is gone, and listed in the background until then', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager, report } = await setup();
          captured.onStreamingChanged(true);
          captured.onStreamingChanged(false);

          report(0);
          // Waiting to be called back is still work (T-023).
          expect(manager.getThreadItems()[0]).toMatchObject({ state: 'working', background: true, canClose: false });

          jest.advanceTimersByTime(60_000);
          // The open tab, so there is nobody to be told it is unread.
          expect(manager.getThreadItems()[0]).toMatchObject({ state: 'idle', canClose: false });
          expect(manager.getThreadItems()[0].background).toBeUndefined();
        } finally {
          jest.useRealTimers();
        }
      });

      it('says it is working in the background, for close_thread, until it is finished', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager, report } = await setup({ withSibling: true });
          captured.onStreamingChanged(true);
          captured.onStreamingChanged(false);
          expect(manager.isWorkingInBackground('qa-tab')).toBe(true);

          report(0);
          // Waiting to be called back is still work.
          expect(manager.isWorkingInBackground('qa-tab')).toBe(true);

          jest.advanceTimersByTime(60_000);
          expect(manager.isWorkingInBackground('qa-tab')).toBe(false);
          expect(manager.isWorkingInBackground('no-such-tab')).toBe(false);
        } finally {
          jest.useRealTimers();
        }
      });

      it('cannot be closed from the list while it waits, though it is not the last in its project', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager, report } = await setup({ withSibling: true });
          const qa = () => manager.getThreadItems().find(item => item.id === 'qa-tab');
          captured.onStreamingChanged(true);
          captured.onStreamingChanged(false);
          expect(qa()).toMatchObject({ background: true, canClose: false });

          report(0);
          expect(qa()).toMatchObject({ background: true, canClose: false });

          jest.advanceTimersByTime(60_000);
          expect(qa()).toMatchObject({ canClose: true });
          expect(qa()?.background).toBeUndefined();
        } finally {
          jest.useRealTimers();
        }
      });

      it('is not told as finished after it is closed while it waits', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager, report } = await setup({ withSibling: true });
          const finished = jest.spyOn(manager as any, 'finishedTurn');
          captured.onStreamingChanged(true);
          captured.onStreamingChanged(false);
          report(0);

          // Closed from its tab, which the list does not allow while it waits.
          await expect(manager.closeTab('qa-tab')).resolves.toBe(true);
          jest.advanceTimersByTime(300_000);
          expect(finished).not.toHaveBeenCalled();
        } finally {
          jest.useRealTimers();
        }
      });

      it('waits to be called back before it counts as finished, and not at all if it is', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager, background } = await setup();
          const finished = jest.spyOn(manager as any, 'finishedTurn');
          captured.onStreamingChanged(true);
          captured.onStreamingChanged(false);

          background.delete('conv-qa');
          manager.backgroundWorkChanged('conv-qa', 0);
          expect(finished).not.toHaveBeenCalled();

          // Called back to write its report: that turn ends the thread's work.
          captured.onStreamingChanged(true);
          jest.advanceTimersByTime(10000);
          expect(finished).not.toHaveBeenCalled();
          captured.onStreamingChanged(false);
          expect(finished).toHaveBeenCalledTimes(1);
        } finally {
          jest.useRealTimers();
        }
      });

      // T-020: the CLI's own recall turn is held by the backend and never makes
      // the tab stream; it shows only as the count rising again with `answering`.
      it('is not finished while it is writing the reply it was called back for (recall within a few seconds)', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager, background } = await setup();
          const finished = jest.spyOn(manager as any, 'finishedTurn');
          captured.onStreamingChanged(true);
          captured.onStreamingChanged(false);

          background.delete('conv-qa');
          manager.backgroundWorkChanged('conv-qa', 0);
          jest.advanceTimersByTime(1000);
          background.set('conv-qa', 1);
          manager.backgroundWorkChanged('conv-qa', 1, true);
          jest.advanceTimersByTime(90_000);
          expect(finished).not.toHaveBeenCalled();

          background.delete('conv-qa');
          manager.backgroundWorkChanged('conv-qa', 0, false);
          jest.advanceTimersByTime(10_000);
          expect(finished).toHaveBeenCalledTimes(1);
          jest.advanceTimersByTime(300_000);
          expect(finished).toHaveBeenCalledTimes(1);
        } finally {
          jest.useRealTimers();
        }
      });

      it('waits for a recall that is slower than a few seconds to begin', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager, background } = await setup();
          const finished = jest.spyOn(manager as any, 'finishedTurn');
          captured.onStreamingChanged(true);
          captured.onStreamingChanged(false);

          background.delete('conv-qa');
          manager.backgroundWorkChanged('conv-qa', 0);
          jest.advanceTimersByTime(8000);
          expect(finished).not.toHaveBeenCalled();

          background.set('conv-qa', 1);
          manager.backgroundWorkChanged('conv-qa', 1, true);
          background.delete('conv-qa');
          manager.backgroundWorkChanged('conv-qa', 0, false);
          jest.advanceTimersByTime(10_000);
          expect(finished).toHaveBeenCalledTimes(1);
        } finally {
          jest.useRealTimers();
        }
      });

      it('keeps waiting when the reply it was called back for starts more background work', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager } = await setup();
          const finished = jest.spyOn(manager as any, 'finishedTurn');
          captured.onStreamingChanged(true);
          captured.onStreamingChanged(false);

          // npm ci ends; the recall starts the build in the background and ends.
          manager.backgroundWorkChanged('conv-qa', 0);
          manager.backgroundWorkChanged('conv-qa', 1, true);
          manager.backgroundWorkChanged('conv-qa', 2, true);
          manager.backgroundWorkChanged('conv-qa', 1, false);
          jest.advanceTimersByTime(300_000);
          expect(finished).not.toHaveBeenCalled();

          // The build ends, and the second recall writes the report.
          manager.backgroundWorkChanged('conv-qa', 0);
          jest.advanceTimersByTime(5000);
          manager.backgroundWorkChanged('conv-qa', 1, true);
          jest.advanceTimersByTime(60_000);
          expect(finished).not.toHaveBeenCalled();
          manager.backgroundWorkChanged('conv-qa', 0, false);
          jest.advanceTimersByTime(300_000);
          expect(finished).toHaveBeenCalledTimes(1);
        } finally {
          jest.useRealTimers();
        }
      });

      it('waits again when a task ended while it was writing its reply', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager } = await setup();
          const finished = jest.spyOn(manager as any, 'finishedTurn');
          captured.onStreamingChanged(true);
          captured.onStreamingChanged(false);

          manager.backgroundWorkChanged('conv-qa', 1, true);  // a task ends and the recall begins in one step
          manager.backgroundWorkChanged('conv-qa', 2, true);  // it starts one more
          manager.backgroundWorkChanged('conv-qa', 1, true);  // which ends while the reply is written
          manager.backgroundWorkChanged('conv-qa', 0, false); // the reply ends
          jest.advanceTimersByTime(20_000);
          expect(finished).not.toHaveBeenCalled();             // the CLI will call it back again

          manager.backgroundWorkChanged('conv-qa', 1, true);
          manager.backgroundWorkChanged('conv-qa', 0, false);
          jest.advanceTimersByTime(10_000);
          expect(finished).toHaveBeenCalledTimes(1);
        } finally {
          jest.useRealTimers();
        }
      });

      // T-023: the recall can begin before the tab's own turn has finished ending.
      it('is finished 4 seconds after a reply that began before its turn ended', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager, report } = await setup();
          const finished = jest.spyOn(manager as any, 'finishedTurn');
          captured.onStreamingChanged(true);
          report(1, true);  // the task ends and the recall begins, while the tab still streams
          captured.onStreamingChanged(false);
          jest.advanceTimersByTime(30_000);
          expect(finished).not.toHaveBeenCalled();

          report(0, false); // the reply ends
          jest.advanceTimersByTime(5000);
          expect(finished).toHaveBeenCalledTimes(1);
          jest.advanceTimersByTime(300_000);
          expect(finished).toHaveBeenCalledTimes(1);
        } finally {
          jest.useRealTimers();
        }
      });

      it('is finished once, at the end of its turn, when it has nothing in the background', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager, background } = await setup();
          background.delete('conv-qa');
          const finished = jest.spyOn(manager as any, 'finishedTurn');
          captured.onStreamingChanged(true);
          captured.onStreamingChanged(false);
          expect(finished).toHaveBeenCalledTimes(1);
          manager.backgroundWorkChanged('conv-qa', 0);
          jest.advanceTimersByTime(300_000);
          expect(finished).toHaveBeenCalledTimes(1);
        } finally {
          jest.useRealTimers();
        }
      });

      it('is finished at once when it is stopped with nothing in the background', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager, background } = await setup();
          background.delete('conv-qa');
          const finished = jest.spyOn(manager as any, 'finishedTurn');
          captured.onStreamingChanged(true);
          // Stop: the turn ends early, the same edge as any other end.
          captured.onStreamingChanged(false);
          expect(finished).toHaveBeenCalledTimes(1);
        } finally {
          jest.useRealTimers();
        }
      });

      it('is finished, once, after a longer limit when nothing calls it back', async () => {
        jest.useFakeTimers();
        try {
          const { captured, manager, background } = await setup();
          const finished = jest.spyOn(manager as any, 'finishedTurn');
          captured.onStreamingChanged(true);
          captured.onStreamingChanged(false);

          background.delete('conv-qa');
          manager.backgroundWorkChanged('conv-qa', 0);
          jest.advanceTimersByTime(10000);
          expect(finished).not.toHaveBeenCalled();
          jest.advanceTimersByTime(60000);

          expect(finished).toHaveBeenCalledTimes(1);
          jest.advanceTimersByTime(300000);
          expect(finished).toHaveBeenCalledTimes(1);
        } finally {
          jest.useRealTimers();
        }
      });

      it('is finished when an answer nobody sent is saved after its last turn ended', async () => {
        // The turn ended with nothing counted, so it was told as finished; the
        // answer that came later never streamed, and must still reach the parent.
        const { captured, manager, background } = await setup();
        const finished = jest.spyOn(manager as any, 'finishedTurn');
        background.delete('conv-qa');
        captured.onStreamingChanged(true);
        captured.onStreamingChanged(false);
        expect(finished).toHaveBeenCalledTimes(1);

        manager.backgroundTurnSaved('conv-qa');

        expect(finished).toHaveBeenCalledTimes(2);
      });

      it('leaves a thread that is waiting on its work to the wait', async () => {
        const { captured, manager } = await setup();
        const finished = jest.spyOn(manager as any, 'finishedTurn');
        captured.onStreamingChanged(true);
        captured.onStreamingChanged(false);

        manager.backgroundTurnSaved('conv-qa');

        expect(finished).not.toHaveBeenCalled();
      });

      it('does not tell a thread that is streaming, which tells when its turn ends', async () => {
        const { captured, manager, background } = await setup();
        const finished = jest.spyOn(manager as any, 'finishedTurn');
        background.delete('conv-qa');
        captured.onStreamingChanged(true);
        (manager.getAllTabs()[0].state as any).isStreaming = true;

        manager.backgroundTurnSaved('conv-qa');

        expect(finished).not.toHaveBeenCalled();
      });
    });

    it('should wire onTitleChanged callback to TabManager callbacks', async () => {
      const onTabTitleChanged = jest.fn();
      const callbacks: TabManagerCallbacks = { onTabTitleChanged };

      let capturedCallbacks: any;
      mockCreateTab.mockImplementation((opts: any) => {
        capturedCallbacks = opts;
        return createMockTabData({ id: 'test-tab' });
      });

      const manager = new TabManager(createMockPlugin(), createMockMcpManager(), createMockEl(), createMockView(), callbacks);
      await manager.createTab();

      capturedCallbacks.onTitleChanged('New Title');

      expect(onTabTitleChanged).toHaveBeenCalledWith('test-tab', 'New Title');
    });

    it('should wire onAttentionChanged callback to TabManager callbacks', async () => {
      const onTabAttentionChanged = jest.fn();
      const callbacks: TabManagerCallbacks = { onTabAttentionChanged };

      let capturedCallbacks: any;
      mockCreateTab.mockImplementation((opts: any) => {
        capturedCallbacks = opts;
        return createMockTabData({ id: 'test-tab' });
      });

      const manager = new TabManager(createMockPlugin(), createMockMcpManager(), createMockEl(), createMockView(), callbacks);
      await manager.createTab();

      capturedCallbacks.onAttentionChanged(true);

      expect(onTabAttentionChanged).toHaveBeenCalledWith('test-tab', true);
    });

    it('should wire onConversationIdChanged callback to sync tab conversationId', async () => {
      const onTabConversationChanged = jest.fn();
      const callbacks: TabManagerCallbacks = { onTabConversationChanged };

      let capturedCallbacks: any;
      const tabData = createMockTabData({ id: 'test-tab', conversationId: null });
      mockCreateTab.mockImplementation((opts: any) => {
        capturedCallbacks = opts;
        return tabData;
      });

      const manager = new TabManager(createMockPlugin(), createMockMcpManager(), createMockEl(), createMockView(), callbacks);
      await manager.createTab();

      // Trigger the onConversationIdChanged callback (simulating conversation creation)
      capturedCallbacks.onConversationIdChanged('new-conv-id');

      // Tab's conversationId should be synced
      expect(tabData.conversationId).toBe('new-conv-id');
      expect(onTabConversationChanged).toHaveBeenCalledWith('test-tab', 'new-conv-id');
    });
  });
});

describe('TabManager - openConversation Current Tab Path', () => {
  let manager: TabManager;
  let plugin: any;

  beforeEach(async () => {
    plugin = createMockPlugin();
    manager = createManager({ plugin });
    await manager.createTab();
  });

  it('should open conversation in current tab when preferNewTab is false', async () => {
    const activeTab = manager.getActiveTab();
    const switchTo = jest.fn().mockResolvedValue(undefined);
    activeTab!.controllers.conversationController = { switchTo } as any;

    plugin.getConversationById.mockResolvedValue({ id: 'conv-to-open' });

    await manager.openConversation('conv-to-open', false);

    expect(switchTo).toHaveBeenCalledWith('conv-to-open');
  });

  it('should open conversation in current tab by default (preferNewTab defaults to false)', async () => {
    const activeTab = manager.getActiveTab();
    const switchTo = jest.fn().mockResolvedValue(undefined);
    activeTab!.controllers.conversationController = { switchTo } as any;

    plugin.getConversationById.mockResolvedValue({ id: 'conv-default' });

    await manager.openConversation('conv-default');

    expect(switchTo).toHaveBeenCalledWith('conv-default');
  });

  it('should not modify tab.conversationId directly (waits for callback)', async () => {
    const activeTab = manager.getActiveTab();
    const switchTo = jest.fn().mockResolvedValue(undefined);
    activeTab!.controllers.conversationController = { switchTo } as any;
    activeTab!.conversationId = null;

    plugin.getConversationById.mockResolvedValue({ id: 'conv-123' });

    await manager.openConversation('conv-123', false);

    // conversationId should NOT be set by openConversation - it's synced via callback
    expect(activeTab!.conversationId).toBeNull();
  });
});

describe('TabManager - Service Initialization Errors', () => {
  it('should restore state without pre-warming any tabs', async () => {
    mockCreateTab.mockReturnValue(
      createMockTabData({ id: 'test-tab', serviceInitialized: false })
    );

    const manager = new TabManager(
      createMockPlugin(),
      createMockMcpManager(),
      createMockEl(),
      createMockView()
    );

    const persistedState: PersistedTabManagerState = {
      openTabs: [{ tabId: 'restored-tab', conversationId: null }],
      activeTabId: 'restored-tab',
    };

    await manager.restoreState(persistedState);

    // No pre-warm: all restored tabs stay cold until send
    expect(mockInitializeTabService).not.toHaveBeenCalled();
  });
});

describe('TabManager - Concurrent Switch Guard', () => {
  it('should prevent concurrent tab switches', async () => {
    const callbacks: TabManagerCallbacks = {
      onTabSwitched: jest.fn(),
    };
    const manager = createManager({ callbacks });

    const tab1 = await manager.createTab();
    const tab2 = await manager.createTab();

    // Set up tab-1 to trigger the async conversationController.switchTo path
    // so that switchToTab hangs mid-execution with isSwitchingTab = true
    let resolveSwitchTo!: () => void;
    const hangingPromise = new Promise<void>(resolve => {
      resolveSwitchTo = resolve;
    });
    tab1!.conversationId = 'conv-1';
    tab1!.state.messages = [];
    tab1!.controllers.conversationController!.switchTo = jest.fn().mockReturnValue(hangingPromise);

    jest.clearAllMocks();

    // Start first switch to tab-1 (will hang on conversationController.switchTo)
    const firstSwitch = manager.switchToTab(tab1!.id);

    // While first switch is in progress, try a second switch.
    // isSwitchingTab is true, so this should return immediately (lines 143-144)
    await manager.switchToTab(tab2!.id);

    expect(mockDeactivateTab).toHaveBeenCalledTimes(1);
    expect(mockActivateTab).toHaveBeenCalledTimes(1);

    // Resolve the hanging first switch
    resolveSwitchTo();
    await firstSwitch;

    expect(callbacks.onTabSwitched).toHaveBeenCalledTimes(1);

    // After first switch completes, isSwitchingTab is false
    // and subsequent switches should work normally
    await manager.switchToTab(tab2!.id);
    expect(callbacks.onTabSwitched).toHaveBeenCalledTimes(2);
  });
});

describe('TabManager - closeTab Edge Cases', () => {
  it('should return false for non-existent tab', async () => {
    const manager = createManager();
    await manager.createTab();

    const result = await manager.closeTab('non-existent-tab');
    expect(result).toBe(false);
  });

  it('should not close last empty tab (preserves warm service)', async () => {
    const manager = createManager({
      tabFactory: () => createMockTabData({ id: 'only-tab' }),
    });
    await manager.createTab();

    const result = await manager.closeTab('only-tab');
    expect(result).toBe(false);
    expect(manager.getTabCount()).toBe(1);
  });

  it('should keep the last conversation tab open', async () => {
    const callbacks: TabManagerCallbacks = {
      onTabCreated: jest.fn(),
      onTabClosed: jest.fn(),
    };

    const manager = createManager({
      callbacks,
      tabFactory: (n) => createMockTabData({
        id: `tab-${n}`,
        conversationId: n === 1 ? 'conv-existing' : null,
      }),
    });
    await manager.createTab();

    jest.clearAllMocks();

    const result = await manager.closeTab('tab-1');

    expect(result).toBe(false);
    expect(manager.getTabCount()).toBe(1);
    expect(mockCreateTab).not.toHaveBeenCalled();
    expect(mockInitializeTabService).not.toHaveBeenCalled();
    expect(callbacks.onTabClosed).not.toHaveBeenCalled();
  });
});

describe('TabManager - forkToNewTab', () => {
  it('should propagate currentNote from context to forked conversation', async () => {
    const mockCreateConversation = jest.fn().mockResolvedValue({ id: 'fork-conv-1', providerId: 'claude' });
    const mockUpdateConversation = jest.fn().mockResolvedValue(undefined);

    const plugin = createMockPlugin({
      createConversation: mockCreateConversation,
      updateConversation: mockUpdateConversation,
    });

    const manager = createManager({ plugin });
    await manager.createTab();

    await manager.forkToNewTab({
      messages: [
        { id: 'msg-1', role: 'user', content: 'hello', timestamp: 1 },
        { id: 'msg-2', role: 'assistant', content: 'hi', timestamp: 2 },
      ] as any,
      sourceSessionId: 'session-1',
      resumeAt: 'assistant-uuid-1',
      currentNote: 'notes/test.md',
    });

    expect(mockUpdateConversation).toHaveBeenCalledWith('fork-conv-1', expect.objectContaining({
      currentNote: 'notes/test.md',
    }));
  });

  it('should not set currentNote when context has none', async () => {
    const mockCreateConversation = jest.fn().mockResolvedValue({ id: 'fork-conv-2', providerId: 'claude' });
    const mockUpdateConversation = jest.fn().mockResolvedValue(undefined);

    const plugin = createMockPlugin({
      createConversation: mockCreateConversation,
      updateConversation: mockUpdateConversation,
    });

    const manager = createManager({ plugin });
    await manager.createTab();

    await manager.forkToNewTab({
      messages: [
        { id: 'msg-1', role: 'user', content: 'hello', timestamp: 1 },
        { id: 'msg-2', role: 'assistant', content: 'hi', timestamp: 2 },
      ] as any,
      sourceSessionId: 'session-1',
      resumeAt: 'assistant-uuid-1',
    });

    const updateCall = mockUpdateConversation.mock.calls[0][1];
    expect(updateCall.currentNote).toBeUndefined();
  });
});

describe('TabManager - forkInCurrentTab', () => {
  it('should create fork conversation and switch active tab to it', async () => {
    const mockCreateConversation = jest.fn().mockResolvedValue({ id: 'fork-conv-1', providerId: 'claude' });
    const mockUpdateConversation = jest.fn().mockResolvedValue(undefined);
    const mockSwitchTo = jest.fn().mockResolvedValue(undefined);

    const plugin = createMockPlugin({
      createConversation: mockCreateConversation,
      updateConversation: mockUpdateConversation,
    });

    let tabCounter = 0;
    mockCreateTab.mockImplementation(() => {
      tabCounter++;
      return createMockTabData({
        id: `tab-${tabCounter}`,
        controllers: {
          conversationController: {
            save: jest.fn().mockResolvedValue(undefined),
            switchTo: mockSwitchTo,
            initializeWelcome: jest.fn(),
            refreshSessionRestartNotice: jest.fn(),
          },
          inputController: { handleApprovalRequest: jest.fn() },
        },
      });
    });

    const manager = new TabManager(
      plugin,
      createMockMcpManager(),
      createMockEl(),
      createMockView()
    );
    await manager.createTab();

    const success = await manager.forkInCurrentTab({
      messages: [{ id: 'msg-1', role: 'user', content: 'hello', timestamp: 1 }] as any,
      sourceSessionId: 'session-1',
      resumeAt: 'assistant-uuid-1',
      currentNote: 'notes/test.md',
      sourceTitle: 'My Chat',
      forkAtUserMessage: 1,
    });

    expect(success).toBe(true);
    expect(mockCreateConversation).toHaveBeenCalled();
    expect(mockUpdateConversation).toHaveBeenCalledWith('fork-conv-1', expect.objectContaining({
      providerState: { forkSource: { sessionId: 'session-1', resumeAt: 'assistant-uuid-1' } },
      currentNote: 'notes/test.md',
    }));
    expect(mockSwitchTo).toHaveBeenCalledWith('fork-conv-1');
  });

  it('should return false when no active tab exists', async () => {
    const plugin = createMockPlugin({
      createConversation: jest.fn().mockResolvedValue({ id: 'fork-conv-2', providerId: 'claude' }),
      updateConversation: jest.fn().mockResolvedValue(undefined),
    });

    const manager = createManager({ plugin });
    // Don't create any tabs

    const success = await manager.forkInCurrentTab({
      messages: [],
      sourceSessionId: 'session-1',
      resumeAt: 'assistant-uuid-1',
    });

    expect(success).toBe(false);
  });

  it('should not check tab count limit', async () => {
    const mockCreateConversation = jest.fn().mockResolvedValue({ id: 'fork-conv-3', providerId: 'claude' });
    const mockUpdateConversation = jest.fn().mockResolvedValue(undefined);
    const mockSwitchTo = jest.fn().mockResolvedValue(undefined);

    const plugin = createMockPlugin({
      createConversation: mockCreateConversation,
      updateConversation: mockUpdateConversation,
      settings: { maxTabs: 3 },
    });

    let tabCounter = 0;
    mockCreateTab.mockImplementation(() => {
      tabCounter++;
      return createMockTabData({
        id: `tab-${tabCounter}`,
        controllers: {
          conversationController: {
            save: jest.fn().mockResolvedValue(undefined),
            switchTo: mockSwitchTo,
            initializeWelcome: jest.fn(),
            refreshSessionRestartNotice: jest.fn(),
          },
          inputController: { handleApprovalRequest: jest.fn() },
        },
      });
    });

    const manager = new TabManager(
      plugin,
      createMockMcpManager(),
      createMockEl(),
      createMockView()
    );

    // Fill all tabs to max
    await manager.createTab();
    await manager.createTab();
    await manager.createTab();

    // forkInCurrentTab should still work even at max tabs
    const success = await manager.forkInCurrentTab({
      messages: [{ id: 'msg-1', role: 'user', content: 'hello', timestamp: 1 }] as any,
      sourceSessionId: 'session-1',
      resumeAt: 'assistant-uuid-1',
    });

    expect(success).toBe(true);
    expect(mockSwitchTo).toHaveBeenCalled();
  });
});

describe('TabManager - switchToTab Session Sync', () => {
  it('should sync service session for already-loaded tab with conversation', async () => {
    jest.clearAllMocks();

    const mockSyncConversationState = jest.fn();
    const mockService = {
      syncConversationState: mockSyncConversationState,
      cleanup: jest.fn(),
      ensureReady: jest.fn().mockResolvedValue(true),
      onReadyStateChange: jest.fn(() => () => {}),
      isReady: jest.fn().mockReturnValue(true),
    };

    let tabCounter = 0;
    mockCreateTab.mockImplementation(() => {
      tabCounter++;
      const tab = createMockTabData({
        id: `tab-${tabCounter}`,
        conversationId: tabCounter === 2 ? 'conv-loaded' : null,
        service: tabCounter === 2 ? mockService : null,
        serviceInitialized: tabCounter === 2,
      });
      // For tab-2, simulate already having messages loaded
      if (tabCounter === 2) {
        tab.state.currentConversationId = 'conv-loaded';
        tab.state.messages = [{ id: 'msg-1', role: 'user', content: 'test' }] as any;
      }
      return tab;
    });

    const plugin = createMockPlugin();
    plugin.getConversationSync = jest.fn().mockReturnValue({
      id: 'conv-loaded',
      messages: [{ id: 'msg-1', role: 'user', content: 'test' }],
      sessionId: 'session-xyz',
      externalContextPaths: ['/some/path'],
    });

    const manager = new TabManager(
      plugin,
      createMockMcpManager(),
      createMockEl(),
      createMockView()
    );

    await manager.createTab(); // tab-1, active
    await manager.createTab(); // tab-2, auto-switches and triggers session sync

    // Should have synced the service session during auto-switch to tab-2
    expect(mockSyncConversationState).toHaveBeenCalledWith(
      expect.objectContaining({ id: 'conv-loaded', sessionId: 'session-xyz' }),
    );
  });
  it('should not sync service session for an already-loaded streaming tab', async () => {
    jest.clearAllMocks();

    const mockSyncConversationState = jest.fn();
    const mockService = {
      syncConversationState: mockSyncConversationState,
    };

    let tabCounter = 0;
    mockCreateTab.mockImplementation(() => {
      tabCounter++;

      if (tabCounter === 1) {
        return createMockTabData({ id: 'tab-1' });
      }

      return createMockTabData({
        id: 'tab-2',
        conversationId: 'conv-streaming',
        service: mockService,
        serviceInitialized: true,
        state: {
          currentConversationId: 'conv-streaming',
          isStreaming: true,
          messages: [{ id: 'msg-1', role: 'user', content: 'test' }],
        },
      });
    });

    const plugin = createMockPlugin();
    plugin.getConversationSync = jest.fn().mockReturnValue({
      id: 'conv-streaming',
      messages: [{ id: 'msg-1', role: 'user', content: 'test' }],
      sessionId: 'session-stream',
      externalContextPaths: ['/some/path'],
    });

    const manager = new TabManager(
      plugin,
      createMockMcpManager(),
      createMockEl(),
      createMockView()
    );

    await manager.createTab();
    const backgroundStreamingTab = await manager.createTab(undefined, undefined, { activate: false });

    jest.clearAllMocks();

    await manager.switchToTab(backgroundStreamingTab!.id);

    expect(plugin.getConversationSync).not.toHaveBeenCalled();
    expect(mockSyncConversationState).not.toHaveBeenCalled();
  });

  it('should not sync service session when local conversation state is pending save', async () => {
    jest.clearAllMocks();

    const mockSyncConversationState = jest.fn();
    const mockService = {
      syncConversationState: mockSyncConversationState,
    };

    let tabCounter = 0;
    mockCreateTab.mockImplementation(() => {
      tabCounter++;

      if (tabCounter === 1) {
        return createMockTabData({ id: 'tab-1' });
      }

      return createMockTabData({
        id: 'tab-2',
        conversationId: 'conv-pending-save',
        service: mockService,
        serviceInitialized: true,
        state: {
          currentConversationId: 'conv-pending-save',
          hasPendingConversationSave: true,
          messages: [{ id: 'msg-1', role: 'user', content: 'test' }],
        },
      });
    });

    const plugin = createMockPlugin();
    plugin.getConversationSync = jest.fn().mockReturnValue({
      id: 'conv-pending-save',
      messages: [],
      sessionId: null,
      externalContextPaths: [],
    });

    const manager = new TabManager(
      plugin,
      createMockMcpManager(),
      createMockEl(),
      createMockView()
    );

    await manager.createTab();
    const pendingSaveTab = await manager.createTab(undefined, undefined, { activate: false });

    jest.clearAllMocks();

    await manager.switchToTab(pendingSaveTab!.id);

    expect(plugin.getConversationSync).not.toHaveBeenCalled();
    expect(mockSyncConversationState).not.toHaveBeenCalled();
  });

  it('should initialize welcome for new tab without conversation', async () => {
    jest.clearAllMocks();

    const mockInitializeWelcome = jest.fn();
    let tabCounter = 0;
    mockCreateTab.mockImplementation(() => {
      tabCounter++;
      const tab = createMockTabData({ id: `tab-${tabCounter}` });
      tab.controllers.conversationController = {
        ...tab.controllers.conversationController,
        initializeWelcome: mockInitializeWelcome,
      };
      return tab;
    });

    const manager = new TabManager(
      createMockPlugin(),
      createMockMcpManager(),
      createMockEl(),
      createMockView()
    );

    await manager.createTab(); // tab-1
    await manager.createTab(); // tab-2 (now active)

    // Switch to tab-1 first so we can switch back to tab-2
    await manager.switchToTab('tab-1');
    mockInitializeWelcome.mockClear();

    // Switch to tab-2 (no conversationId, no messages -> should call initializeWelcome)
    await manager.switchToTab('tab-2');

    expect(mockInitializeWelcome).toHaveBeenCalled();
  });
});

describe('TabManager - handleForkRequest (modal dispatch)', () => {
  it('should fork to new tab when user selects "new-tab"', async () => {
    mockChooseForkTarget.mockResolvedValue('new-tab');

    const mockCreateConversation = jest.fn().mockResolvedValue({ id: 'fork-conv-1', providerId: 'claude' });
    const mockUpdateConversation = jest.fn().mockResolvedValue(undefined);

    const plugin = createMockPlugin({
      createConversation: mockCreateConversation,
      updateConversation: mockUpdateConversation,
    });

    let capturedForkCallback: any;
    mockInitializeTabControllers.mockImplementation(
      (_tab: any, _plugin: any, _view: any, forkCb: any) => {
        capturedForkCallback = forkCb;
      }
    );

    const manager = createManager({ plugin });
    await manager.createTab();

    // Invoke the fork callback that was passed to initializeTabControllers
    await capturedForkCallback({
      messages: [{ id: 'msg-1', role: 'user', content: 'hello', timestamp: 1 }],
      sourceSessionId: 'session-1',
      resumeAt: 'asst-uuid-1',
      sourceTitle: 'Test Chat',
      forkAtUserMessage: 1,
    });

    expect(mockChooseForkTarget).toHaveBeenCalled();
    expect(mockCreateConversation).toHaveBeenCalled();
    expect(mockUpdateConversation).toHaveBeenCalled();
  });

  it('should fork in current tab when user selects "current-tab"', async () => {
    mockChooseForkTarget.mockResolvedValue('current-tab');

    const mockCreateConversation = jest.fn().mockResolvedValue({ id: 'fork-conv-2', providerId: 'claude' });
    const mockUpdateConversation = jest.fn().mockResolvedValue(undefined);
    const mockSwitchTo = jest.fn().mockResolvedValue(undefined);

    const plugin = createMockPlugin({
      createConversation: mockCreateConversation,
      updateConversation: mockUpdateConversation,
    });

    let capturedForkCallback: any;
    let tabCounter = 0;
    mockCreateTab.mockImplementation(() => {
      tabCounter++;
      return createMockTabData({
        id: `tab-${tabCounter}`,
        controllers: {
          conversationController: {
            save: jest.fn().mockResolvedValue(undefined),
            switchTo: mockSwitchTo,
            initializeWelcome: jest.fn(),
            refreshSessionRestartNotice: jest.fn(),
          },
          inputController: { handleApprovalRequest: jest.fn() },
        },
      });
    });
    mockInitializeTabControllers.mockImplementation(
      (_tab: any, _plugin: any, _view: any, forkCb: any) => {
        capturedForkCallback = forkCb;
      }
    );

    const manager = new TabManager(
      plugin,
      createMockMcpManager(),
      createMockEl(),
      createMockView()
    );
    await manager.createTab();

    await capturedForkCallback({
      messages: [],
      sourceSessionId: 'session-1',
      resumeAt: 'asst-uuid-1',
    });

    expect(mockChooseForkTarget).toHaveBeenCalled();
    expect(mockSwitchTo).toHaveBeenCalledWith('fork-conv-2');
  });

  it('should do nothing when user cancels modal', async () => {
    mockChooseForkTarget.mockResolvedValue(null);

    const mockCreateConversation = jest.fn();
    const plugin = createMockPlugin({ createConversation: mockCreateConversation });

    let capturedForkCallback: any;
    mockInitializeTabControllers.mockImplementation(
      (_tab: any, _plugin: any, _view: any, forkCb: any) => {
        capturedForkCallback = forkCb;
      }
    );

    const manager = createManager({ plugin });
    await manager.createTab();

    await capturedForkCallback({
      messages: [],
      sourceSessionId: 'session-1',
      resumeAt: 'asst-uuid-1',
    });

    expect(mockChooseForkTarget).toHaveBeenCalled();
    expect(mockCreateConversation).not.toHaveBeenCalled();
  });
});

describe('TabManager - forkToNewTab at max tabs', () => {
  it('should return null when at max tabs', async () => {
    jest.clearAllMocks();

    const plugin = createMockPlugin();
    // Use a small explicit limit so the fork path reaches capacity quickly.
    plugin.settings.maxTabs = 3;
    plugin.createConversation = jest.fn().mockResolvedValue({ id: 'fork-conv', providerId: 'claude' });
    plugin.updateConversation = jest.fn().mockResolvedValue(undefined);

    let tabCounter = 0;
    mockCreateTab.mockImplementation(() => {
      tabCounter++;
      return createMockTabData({ id: `tab-${tabCounter}` });
    });

    const manager = new TabManager(
      plugin,
      createMockMcpManager(),
      createMockEl(),
      createMockView()
    );

    await manager.createTab();
    await manager.createTab();
    await manager.createTab();
    expect(manager.getTabCount()).toBe(3);

    const result = await manager.forkToNewTab({
      messages: [],
      sourceSessionId: 'session-1',
      resumeAt: 'asst-uuid',
    });

    expect(result).toBeNull();
  });
});

describe('TabManager - createForkConversation', () => {
  it('should set forkSource with sessionId and resumeAt', async () => {
    const mockCreateConversation = jest.fn().mockResolvedValue({ id: 'fork-conv-1', providerId: 'claude' });
    const mockUpdateConversation = jest.fn().mockResolvedValue(undefined);

    const plugin = createMockPlugin({
      createConversation: mockCreateConversation,
      updateConversation: mockUpdateConversation,
    });

    const manager = createManager({ plugin });
    await manager.createTab();

    await manager.forkToNewTab({
      messages: [],
      sourceSessionId: 'session-abc',
      resumeAt: 'asst-uuid-xyz',
    });

    expect(mockUpdateConversation).toHaveBeenCalledWith('fork-conv-1', expect.objectContaining({
      providerState: { forkSource: { sessionId: 'session-abc', resumeAt: 'asst-uuid-xyz' } },
    }));
  });

  it('should create the fork conversation with the source provider', async () => {
    const mockCreateConversation = jest.fn().mockResolvedValue({ id: 'fork-conv-codex', providerId: 'codex' });
    const mockUpdateConversation = jest.fn().mockResolvedValue(undefined);

    const plugin = createMockPlugin({
      createConversation: mockCreateConversation,
      updateConversation: mockUpdateConversation,
    });

    const manager = createManager({ plugin });
    await manager.createTab();

    await manager.forkToNewTab({
      messages: [],
      providerId: 'codex',
      sourceSessionId: 'session-codex',
      resumeAt: 'asst-codex',
    });

    // `null`, not omitted: a fork of a chat without a project must not join the selected one.
    expect(mockCreateConversation).toHaveBeenCalledWith({ providerId: 'codex', projectId: null });
  });

  it('keeps a fork in the project of its source', async () => {
    const mockCreateConversation = jest.fn().mockResolvedValue({ id: 'fork-conv-a', providerId: 'codex' });
    const manager = createManager({
      plugin: createMockPlugin({
        createConversation: mockCreateConversation,
        updateConversation: jest.fn().mockResolvedValue(undefined),
      }),
    });
    await manager.createTab();

    await manager.forkToNewTab({
      messages: [],
      providerId: 'codex',
      sourceSessionId: 'session-codex',
      resumeAt: 'asst-codex',
      projectId: 'project-a',
    });

    expect(mockCreateConversation).toHaveBeenCalledWith({ providerId: 'codex', projectId: 'project-a' });
  });

  it('should not set title when sourceTitle is undefined', async () => {
    const mockCreateConversation = jest.fn().mockResolvedValue({ id: 'fork-conv-1', providerId: 'claude' });
    const mockUpdateConversation = jest.fn().mockResolvedValue(undefined);

    const plugin = createMockPlugin({
      createConversation: mockCreateConversation,
      updateConversation: mockUpdateConversation,
    });

    const manager = createManager({ plugin });
    await manager.createTab();

    await manager.forkToNewTab({
      messages: [],
      sourceSessionId: 'session-1',
      resumeAt: 'asst-uuid-1',
      // no sourceTitle
    });

    const updateCall = mockUpdateConversation.mock.calls[0][1];
    expect(updateCall.title).toBeUndefined();
  });
});

describe('TabManager - buildForkTitle', () => {
  function setupTitleTest(existingTitles: string[] = []) {
    const mockCreateConversation = jest.fn().mockResolvedValue({ id: 'fork-conv', providerId: 'claude' });
    const mockUpdateConversation = jest.fn().mockResolvedValue(undefined);

    const plugin = createMockPlugin({
      createConversation: mockCreateConversation,
      updateConversation: mockUpdateConversation,
      getConversationList: jest.fn().mockReturnValue(
        existingTitles.map((t, i) => ({ id: `conv-${i}`, title: t }))
      ),
    });

    return { plugin, mockUpdateConversation };
  }

  it('should format title as "Fork: {source} (#{num})"', async () => {
    const { plugin, mockUpdateConversation } = setupTitleTest();
    const manager = createManager({ plugin });
    await manager.createTab();

    await manager.forkToNewTab({
      messages: [],
      sourceSessionId: 'session-1',
      resumeAt: 'asst-uuid-1',
      sourceTitle: 'My Chat',
      forkAtUserMessage: 3,
    });

    const updateCall = mockUpdateConversation.mock.calls[0][1];
    expect(updateCall.title).toBe('Fork: My Chat (#3)');
  });

  it('should format title without message number when not provided', async () => {
    const { plugin, mockUpdateConversation } = setupTitleTest();
    const manager = createManager({ plugin });
    await manager.createTab();

    await manager.forkToNewTab({
      messages: [],
      sourceSessionId: 'session-1',
      resumeAt: 'asst-uuid-1',
      sourceTitle: 'My Chat',
    });

    const updateCall = mockUpdateConversation.mock.calls[0][1];
    expect(updateCall.title).toBe('Fork: My Chat');
  });

  it('should truncate long source titles', async () => {
    const { plugin, mockUpdateConversation } = setupTitleTest();
    const manager = createManager({ plugin });
    await manager.createTab();

    const longTitle = 'A'.repeat(200);
    await manager.forkToNewTab({
      messages: [],
      sourceSessionId: 'session-1',
      resumeAt: 'asst-uuid-1',
      sourceTitle: longTitle,
      forkAtUserMessage: 1,
    });

    const updateCall = mockUpdateConversation.mock.calls[0][1];
    expect(updateCall.title.length).toBeLessThanOrEqual(100);
    // The shared truncation marks a cut the same way wherever it happens, so a
    // fork no longer ends in its own private ellipsis character.
    expect(updateCall.title).toContain('...');
    expect(updateCall.title).toContain('Fork: ');
    expect(updateCall.title).toContain('(#1)');
  });

  it('should cut a forked title on a word boundary', async () => {
    const source = 'Diagnose the failing deployment pipeline and its cascading effects on the staging environment today';
    const { plugin, mockUpdateConversation } = setupTitleTest();
    const manager = createManager({ plugin });
    await manager.createTab();

    await manager.forkToNewTab({
      messages: [],
      sourceSessionId: 'session-1',
      resumeAt: 'asst-uuid-1',
      sourceTitle: source,
      forkAtUserMessage: 1,
    });

    const updateCall = mockUpdateConversation.mock.calls[0][1];
    const kept = (updateCall.title as string).slice('Fork: '.length).replace('... (#1)', '');

    expect(updateCall.title.length).toBeLessThanOrEqual(100);
    // The kept text is a whole-word prefix of the source: the next character
    // the cut dropped was a space, not the middle of a word.
    expect(source.startsWith(kept)).toBe(true);
    expect(source[kept.length]).toBe(' ');
  });

  it('should deduplicate title when same fork title exists', async () => {
    const { plugin, mockUpdateConversation } = setupTitleTest(['Fork: My Chat (#1)']);
    const manager = createManager({ plugin });
    await manager.createTab();

    await manager.forkToNewTab({
      messages: [],
      sourceSessionId: 'session-1',
      resumeAt: 'asst-uuid-1',
      sourceTitle: 'My Chat',
      forkAtUserMessage: 1,
    });

    const updateCall = mockUpdateConversation.mock.calls[0][1];
    expect(updateCall.title).toBe('Fork: My Chat (#1) 2');
  });

  it('should find next available dedup number', async () => {
    const { plugin, mockUpdateConversation } = setupTitleTest([
      'Fork: My Chat (#1)',
      'Fork: My Chat (#1) 2',
      'Fork: My Chat (#1) 3',
    ]);
    const manager = createManager({ plugin });
    await manager.createTab();

    await manager.forkToNewTab({
      messages: [],
      sourceSessionId: 'session-1',
      resumeAt: 'asst-uuid-1',
      sourceTitle: 'My Chat',
      forkAtUserMessage: 1,
    });

    const updateCall = mockUpdateConversation.mock.calls[0][1];
    expect(updateCall.title).toBe('Fork: My Chat (#1) 4');
  });
});

describe('TabManager project scopes', () => {
  const projects = () => ({
    contextEngine: {
      activeProjectWorkspaceId: '',
      projectWorkspaces: [
        { id: 'a', name: 'Alpha', workingFolder: 'Projects/A' },
        { id: 'b', name: '', workingFolder: 'Projects/B' },
      ],
    },
  });

  function setup(maxTabs = 5) {
    const manager: { current?: TabManager } = {};
    const plugin = createMockPlugin({
      settings: { maxTabs, ...projects() },
      saveSettings: jest.fn().mockResolvedValue(undefined),
      refreshProjects: jest.fn(() => { void manager.current?.syncProjectScope(); }),
    });
    manager.current = createManager({ plugin });
    return { manager: manager.current, plugin };
  }

  const shownProjects = (manager: TabManager) => manager.getShownTabIds()
    .map(id => manager.getTab(id)!.projectId);

  it('gives a project a tab of its own and shows only that project', async () => {
    const { manager, plugin } = setup();
    await manager.createTab();

    await manager.selectProject('a');

    expect(plugin.settings.contextEngine.activeProjectWorkspaceId).toBe('a');
    expect(shownProjects(manager)).toEqual(['a']);
    expect(manager.getTabBarItems()).toHaveLength(1);
    expect(manager.getTabCount()).toBe(2);
  });

  it('returns to the tab last read in a project', async () => {
    const { manager } = setup();
    await manager.createTab();
    await manager.selectProject('a');
    const first = manager.getActiveTabId()!;
    manager.getTab(first)!.dom.inputEl.value = 'draft';
    const second = (await manager.createTab())!;
    await manager.switchToTab(first);

    await manager.selectProject(null);
    await manager.selectProject('a');

    expect(manager.getActiveTabId()).toBe(first);
    expect(manager.getShownTabIds()).toEqual([first, second.id]);
  });

  it('keeps one tab in each project it has shown, across a restart', async () => {
    const { manager } = setup();
    await manager.createTab();
    await manager.selectProject('a');
    await manager.selectProject('b');
    await manager.selectProject(null);
    await manager.selectProject('a');

    expect(manager.getTabCount()).toBe(3);
    expect(manager.getPersistedState().openTabs.map(tab => tab.projectId ?? null))
      .toEqual([null, 'a', 'b']);
  });

  it('counts the tab limit in each project on its own', async () => {
    const { manager } = setup(3);
    await manager.createTab();
    await manager.createTab();
    await manager.createTab();
    expect(manager.canCreateTab()).toBe(false);

    await manager.selectProject('a');

    expect(manager.canCreateTab()).toBe(true);
    await expect(manager.createTab()).resolves.not.toBeNull();
    await expect(manager.createTab()).resolves.not.toBeNull();
    await expect(manager.createTab()).resolves.toBeNull();
    await expect(manager.createTab(null, undefined, { projectId: 'b' })).resolves.not.toBeNull();
  });

  it('restores every stored tab, even after the limit was lowered', async () => {
    const { manager } = setup();
    await manager.createTab();
    await manager.createTab();
    await manager.selectProject('a');
    const state = manager.getPersistedState();
    const restored = setup(1).manager;

    await restored.restoreState(state);

    expect(restored.getAllTabs().map(tab => tab.id)).toEqual(state.openTabs.map(tab => tab.tabId));
    expect(restored.getActiveTabId()).toBe(state.activeTabId);
  });

  it('follows the tab it is asked to show', async () => {
    const { manager, plugin } = setup();
    const vault = (await manager.createTab())!;
    await manager.selectProject('a');

    await manager.switchToTab(vault.id);

    expect(plugin.settings.contextEngine.activeProjectWorkspaceId).toBe('');
  });

  it('will not close the only tab of a project', async () => {
    const { manager } = setup();
    await manager.createTab();
    await manager.selectProject('a');

    await expect(manager.closeTab(manager.getActiveTabId()!)).resolves.toBe(false);
  });

  it('follows a selection changed elsewhere', async () => {
    const { manager, plugin } = setup();
    await manager.createTab();

    plugin.settings.contextEngine.activeProjectWorkspaceId = 'b';
    await manager.syncProjectScope();

    expect(shownProjects(manager)).toEqual(['b']);
  });

  it('opens a conversation under its own project, reopening a closed one', async () => {
    const { manager, plugin } = setup();
    await manager.createTab();
    plugin.settings.contextEngine.projectWorkspaces[0].closed = true;
    plugin.getConversationSync.mockReturnValue({ id: 'conv', projectId: 'a' });

    await manager.openConversation('conv');

    expect(plugin.settings.contextEngine.projectWorkspaces[0].closed).toBeUndefined();
    expect(manager.getShownTabIds()).toEqual([manager.getActiveTabId()]);
    expect(manager.getActiveTab()!.controllers.conversationController!.switchTo).toHaveBeenCalledWith('conv');
    expect(manager.getActiveTab()!.projectId).toBe('a');
  });

  it('names the scopes and marks the ones with work waiting', async () => {
    const { manager } = setup();
    const vault = (await manager.createTab())!;
    await manager.selectProject('a');
    vault.state.isStreaming = true;

    expect(manager.getProjectBarItems()).toEqual([
      expect.objectContaining({ id: null, isActive: false, isStreaming: true }),
      expect.objectContaining({ id: 'a', label: 'Alpha', isActive: true, isStreaming: false }),
      expect.objectContaining({ id: 'b', label: 'B', folder: 'Projects/B' }),
    ]);
  });

  it('lets go of a project that is being closed', async () => {
    const { manager, plugin } = setup();
    await manager.createTab();
    await manager.selectProject('a');
    manager.getActiveTab()!.dom.inputEl.value = 'draft';

    await manager.releaseProject('a');

    expect(manager.getTabCount()).toBe(1);
    expect(plugin.settings.contextEngine.activeProjectWorkspaceId).toBe('');
  });

  it('stores which project each unstarted tab and scope belonged to', async () => {
    const { manager } = setup();
    const vault = (await manager.createTab())!;
    await manager.selectProject('a');

    const state = manager.getPersistedState();

    expect(state.openTabs[1]).toEqual(expect.objectContaining({ projectId: 'a' }));
    expect(state.lastTabByProject).toEqual({ '': vault.id, a: manager.getActiveTabId() });
  });
});


/**
 * A restore loads only the tab that is shown (T-072). The rest keep their
 * heading and open their projection — read the conversation and draw it — when
 * they are bound: shown, or loaded by an inbox answer or a child's notice.
 */
describe('TabManager - restoring only the tab that is shown', () => {
  const CONVERSATIONS = ['conv-1', 'conv-2', 'conv-3', 'conv-4', 'conv-5'];
  const saved: PersistedTabManagerState = {
    openTabs: [
      ...CONVERSATIONS.map((conversationId, index) => ({ tabId: `tab-${index + 1}`, conversationId })),
      { tabId: 'tab-blank', conversationId: null },
    ],
    activeTabId: 'tab-3',
  };

  function conversation(id: string): any {
    return {
      id,
      providerId: 'claude',
      title: `Title of ${id}`,
      messages: [{ id: `msg-${id}`, role: 'user', content: `Hello from ${id}`, timestamp: 1 }],
    };
  }

  function setup(options: {
    unfinished?: string[];
    noCoordinator?: boolean;
    /** Each tab saves through a real `ConversationController.save`, not the double below. */
    realSave?: boolean;
    /** These conversations fail to load: `switchTo` throws for them. */
    failingLoads?: string[];
  } = {}) {
    jest.clearAllMocks();
    mockCatalogModules.claude = { execution: { descriptor: { backendId: 'claude-cli' } } };
    const coordinator = {
      // Opening a projection reads the conversation and draws it: counted here.
      attach: jest.fn(async (_id: string, _listener: unknown) => () => undefined),
      attachInteractionPresenter: jest.fn(() => () => undefined),
      hasUnfinishedWork: jest.fn((id: string) => (options.unfinished ?? []).includes(id)),
    };
    const composition = {
      coordinator,
      bindSurface: () => {
        let release: (() => void) | null = null;
        return {
          open: async (id: string, source: typeof coordinator) => {
            release?.();
            release = await source.attach(id, () => undefined);
          },
          detach: () => { release?.(); release = null; },
          settled: async () => undefined,
        };
      },
    };
    const views: any[] = [];
    let duplicates = 0;
    const plugin = createMockPlugin({
      settings: { maxTabs: 10 },
      // The transcript read: what a restore used to do for every tab.
      getConversationById: jest.fn(async (id: string) => {
        await Promise.resolve();
        return conversation(id);
      }),
      // The heading settings loading has already read.
      getConversationSync: jest.fn((id: string) => conversation(id)),
      getChatExecution: options.noCoordinator
        ? () => { throw new Error('Chat execution is not available before plugin load.'); }
        : () => composition,
      getAllViews: () => views,
      createConversation: jest.fn(async () => ({ id: `dup-${++duplicates}` })),
      updateConversation: jest.fn().mockResolvedValue(undefined),
      deleteConversation: jest.fn().mockResolvedValue(undefined),
      recordDebugLog: jest.fn(),
    });
    mockCreateTab.mockImplementation((opts: any) => {
      const tab = createMockTabData({
        id: opts.tabId ?? `tab-new-${Math.random().toString(36).slice(2, 7)}`,
        conversationId: opts.conversation?.id ?? null,
        lifecycleState: opts.conversation ? 'bound_cold' : 'blank',
        execution: null,
        controllers: {
          conversationController: {
            initializeWelcome: jest.fn(),
            refreshSessionRestartNotice: jest.fn(),
            // As the real one: reads the conversation, then binds the tab to it.
            switchTo: jest.fn(async (id: string) => {
              if (options.failingLoads?.includes(id)) throw new Error(`Cannot read ${id}`);
              // The real one saves what the tab holds before it loads. It checks
              // first; this does not, so the save alone has to hold the line.
              if (options.realSave) await tab.controllers.conversationController.save();
              const loaded = await plugin.getConversationById(id);
              tab.state.messages = [...loaded.messages];
              tab.state.currentConversationId = id;
              opts.onConversationIdChanged?.(id);
            }),
            // As the real one: a tab holding no conversation and no messages saves nothing.
            save: jest.fn(async () => {
              if (!tab.state.currentConversationId && tab.state.messages.length === 0) return;
              await plugin.updateConversation(tab.state.currentConversationId, { messages: tab.state.messages });
            }),
          },
          inputController: {
            handleApprovalRequest: jest.fn(),
            sendMessage: jest.fn().mockResolvedValue(undefined),
          },
        },
      });
      if (options.realSave) {
        // The save every closing, switching and unloading path calls, wired to
        // the tab as `Tab.ts` wires it — including the binding it may adopt.
        const real = new ConversationController({
          plugin,
          state: tab.state,
          getBoundConversationId: () => tab.conversationId ?? tab.state.currentConversationId ?? null,
          getFileContextManager: () => null,
          getExternalContextSelector: () => null,
          getMcpServerSelector: () => null,
          getAgentService: () => null,
        } as any);
        tab.controllers.conversationController.save = jest.fn(
          (...args: Parameters<ConversationController['save']>) => real.save(...args),
        );
      }
      tab.onStreamingChanged = opts.onStreamingChanged;
      return tab;
    });
    const view: any = { leaf: { id: 'leaf-1' }, getTabManager: () => manager };
    const manager = new TabManager(plugin, createMockMcpManager(), createMockEl(), view);
    views.push(view);
    return { manager, plugin, coordinator };
  }

  function opened(coordinator: { attach: jest.Mock }): string[] {
    return [...new Set(coordinator.attach.mock.calls.map(call => call[0] as string))].sort();
  }

  function transcriptsRead(plugin: any): string[] {
    return [...new Set<string>(plugin.getConversationById.mock.calls.map((call: any[]) => call[0]))].sort();
  }

  async function settle(): Promise<void> {
    for (let i = 0; i < 10; i++) await Promise.resolve();
  }

  it('reads and opens only the conversation of the tab that is shown', async () => {
    const { manager, plugin, coordinator } = setup();

    await manager.restoreState(saved);
    await settle();

    expect(manager.getTabCount()).toBe(6);
    expect(manager.getActiveTabId()).toBe('tab-3');
    expect(transcriptsRead(plugin)).toEqual(['conv-3']);
    expect(opened(coordinator)).toEqual(['conv-3']);
    for (const id of ['tab-1', 'tab-2', 'tab-4', 'tab-5']) {
      const tab = manager.getTab(id)!;
      // Still the tab of its conversation, with nothing read into it.
      expect(tab.conversationId).toBe(`conv-${id.slice(-1)}`);
      expect(tab.projectionDeferred).toBe(true);
      expect(tab.state.currentConversationId).toBeNull();
      expect(tab.state.messages).toEqual([]);
    }
    expect(manager.getTab('tab-3')!.projectionDeferred).toBe(false);
    expect(manager.getTab('tab-blank')!.projectionDeferred).toBeUndefined();
  });

  it('opens at once a conversation the kernel is still doing a turn for', async () => {
    const { manager, plugin, coordinator } = setup({ unfinished: ['conv-1'] });

    await manager.restoreState(saved);
    await settle();

    expect(transcriptsRead(plugin)).toEqual(['conv-1', 'conv-3']);
    expect(opened(coordinator)).toEqual(['conv-1', 'conv-3']);
    expect(manager.getTab('tab-1')!.projectionDeferred).toBeFalsy();
  });

  it('reads every tab, as before, when the kernel cannot be asked yet', async () => {
    const { manager, plugin } = setup({ noCoordinator: true });

    await manager.restoreState(saved);
    await settle();

    expect(transcriptsRead(plugin)).toEqual(CONVERSATIONS);
    expect(manager.getAllTabs().some(tab => tab.projectionDeferred)).toBe(false);
  });

  it('loads the tab shown instead when the one saved as shown is not restored', async () => {
    const { manager, plugin, coordinator } = setup();

    await manager.restoreState({ ...saved, activeTabId: 'tab-gone' });
    await settle();

    expect(manager.getActiveTabId()).toBe('tab-1');
    expect(transcriptsRead(plugin)).toEqual(['conv-1']);
    expect(opened(coordinator)).toEqual(['conv-1']);
  });

  it('opens a tab restored unread once when it is bound, as an inbox answer binds it', async () => {
    const { manager, coordinator } = setup();
    await manager.restoreState(saved);
    await settle();
    // Found by its conversation, so an answer is delivered here rather than to a second tab.
    expect(manager.holdsConversation('conv-1')).toBe(true);
    const tab = manager.getTab('tab-1')!;

    await expect(bindTabToConversation(tab, 'conv-1')).resolves.toEqual({ ok: true });
    await expect(bindTabToConversation(tab, 'conv-1')).resolves.toEqual({ ok: true });
    await manager.switchToTab('tab-1');
    await settle();

    expect(tab.controllers.conversationController!.switchTo).toHaveBeenCalledTimes(1);
    expect(coordinator.attach.mock.calls.filter(call => call[0] === 'conv-1')).toHaveLength(1);
    expect(tab.projectionDeferred).toBe(false);
    expect(tab.state.messages).toHaveLength(1);
    expect(manager.getAllTabs().filter(candidate => candidate.conversationId === 'conv-1')).toHaveLength(1);
  });

  it('opens a tab restored unread when it is switched to', async () => {
    const { manager, coordinator } = setup();
    await manager.restoreState(saved);
    await settle();

    await manager.switchToTab('tab-4');
    await settle();

    expect(opened(coordinator)).toEqual(['conv-3', 'conv-4']);
    expect(manager.getTab('tab-4')!.state.currentConversationId).toBe('conv-4');
  });

  describe('telling a parent restored unread that its child finished', () => {
    afterEach(() => {
      jest.useRealTimers();
    });

    it('loads the parent once and tells it once', async () => {
      jest.useFakeTimers();
      const { manager, coordinator } = setup();
      await manager.restoreState(saved);
      await settle();
      const child = manager.getTab('tab-3')! as any;
      child.role = { parent: { conversationId: 'conv-1' } };
      const parent = manager.getTab('tab-1')!;

      child.onStreamingChanged(true);
      child.onStreamingChanged(false);
      await jest.advanceTimersByTimeAsync(1600);
      await settle();

      expect(parent.controllers.conversationController!.switchTo).toHaveBeenCalledTimes(1);
      expect(parent.controllers.inputController!.sendMessage).toHaveBeenCalledTimes(1);
      expect(coordinator.attach.mock.calls.filter(call => call[0] === 'conv-1')).toHaveLength(1);
    });
  });

  it('writes nothing when a tab restored unread is closed or left', async () => {
    const { manager, plugin } = setup();
    await manager.restoreState(saved);
    await settle();

    // `close_thread` and a person closing the tab both come here.
    await expect(manager.closeTab('tab-1')).resolves.toBe(true);
    await manager.closeTab('tab-2', true);
    await manager.switchToTab('tab-4');
    await manager.switchToTab('tab-3');
    await settle();

    // Neither saved its empty list of messages over the conversation.
    const written = plugin.updateConversation.mock.calls.map((call: any[]) => call[0]);
    expect(written).not.toContain('conv-1');
    expect(written).not.toContain('conv-2');
    expect(written).not.toContain(null);
  });

  it('loads a tab restored unread before duplicating it, so the copy is not empty', async () => {
    const { manager, plugin } = setup();
    await manager.restoreState(saved);
    await settle();
    const source = manager.getTab('tab-2')!;

    const duplicate = await manager.duplicateTab('tab-2');

    expect(duplicate).not.toBeNull();
    expect(source.controllers.conversationController!.switchTo).toHaveBeenCalledWith('conv-2');
    expect(plugin.updateConversation).toHaveBeenCalledWith('dup-1', expect.objectContaining({
      messages: [expect.objectContaining({ id: 'msg-conv-2' })],
    }));
  });

  it('lists a tab restored unread in the Threads view as it lists a loaded one', async () => {
    const { manager } = setup();
    await manager.restoreState(saved);
    await settle();
    (manager.getTab('tab-2') as any).role = { parent: { conversationId: 'conv-1' } };

    const items = manager.getThreadItems();
    const unread = items.find(item => item.id === 'tab-2')!;
    const shown = items.find(item => item.id === 'tab-3')!;

    expect(unread.state).toBe('idle');
    expect(unread.title).toBe(shown.title);
    // Its parent is found by conversation though neither has been read.
    expect(unread.parentId).toBe('tab-1');
  });

  /**
   * The double `save` above copies the real one's rule; this runs the real one.
   * A tab restored unread holds its conversation's id and nothing else, and the
   * real save adopts a bound id only when there are messages to write
   * (`adoptBoundConversationId`). Were that to change, every unread tab would
   * write its empty list over its conversation on the first close or switch.
   */
  it('writes nothing through the real save when a tab restored unread is closed, left, saved or unloaded', async () => {
    const { manager, plugin } = setup({ realSave: true });
    await manager.restoreState(saved);
    await settle();
    const unread = ['tab-1', 'tab-2', 'tab-4', 'tab-5'].map(id => manager.getTab(id)!);

    // Saved directly, as an autosave does.
    await unread[2].controllers.conversationController!.save();
    await unread[2].controllers.conversationController!.save(true);
    // `close_thread` and a person closing the tab both come here.
    await expect(manager.closeTab('tab-1')).resolves.toBe(true);
    await manager.closeTab('tab-2', true);
    // Left: the tab switched away from is saved first.
    await manager.switchToTab('tab-5');
    await manager.switchToTab('tab-3');
    await settle();
    // Obsidian closing saves every tab still open.
    await manager.destroy();

    expect(unread[2].controllers.conversationController!.save).toHaveBeenCalled();
    const written = plugin.updateConversation.mock.calls.map((call: any[]) => call[0]);
    for (const id of ['conv-1', 'conv-2', 'conv-4']) expect(written).not.toContain(id);
    expect(written).not.toContain(null);
    expect(written).not.toContain(undefined);
    // Nor was a conversation created for an empty tab.
    expect(plugin.createConversation).not.toHaveBeenCalled();
    // The unread tab kept its binding, so a restart restores it as it was.
    expect(unread[2].state.currentConversationId).toBeNull();
    expect(unread[2].conversationId).toBe('conv-4');
  });

  it('saves a tab restored unread through the real save once it is loaded, so the check above is not vacuous', async () => {
    const { manager, plugin } = setup({ realSave: true });
    await manager.restoreState(saved);
    await settle();

    // Loaded by being shown, then closed: now it has messages, and they are its own.
    await manager.switchToTab('tab-4');
    await settle();
    expect(plugin.updateConversation).not.toHaveBeenCalled();
    await expect(manager.closeTab('tab-4')).resolves.toBe(true);

    expect(plugin.updateConversation).toHaveBeenCalledWith('conv-4', expect.objectContaining({
      messages: [expect.objectContaining({ id: 'msg-conv-4' })],
    }));
  });

  /**
   * A turn that starts for a conversation after the restore has left its tab
   * unread. No path that does this was found (T-074): inbox answers and a
   * child's notice bind the tab first, and a dispatched worker writes into a
   * conversation of its own. These keep what happens today if one appears.
   */
  describe('a turn that starts for a tab restored unread', () => {
    it('is opened, once, when the tab is bound', async () => {
      const unfinished: string[] = [];
      const { manager, coordinator } = setup({ unfinished });
      await manager.restoreState(saved);
      await settle();
      expect(manager.getTab('tab-1')!.projectionDeferred).toBe(true);

      // The kernel starts a turn for it after the restore.
      unfinished.push('conv-1');
      await manager.switchToTab('tab-1');
      await settle();

      const tab = manager.getTab('tab-1')!;
      expect(tab.projectionDeferred).toBe(false);
      expect(tab.state.currentConversationId).toBe('conv-1');
      // Opening the projection is what lets the coordinator adopt the turn.
      expect(coordinator.attach.mock.calls.filter(call => call[0] === 'conv-1')).toHaveLength(1);
    });

    it('shows the tab as working in the Threads view while its conversation reports work', async () => {
      const { manager, plugin } = setup();
      const working = new Set<string>();
      plugin.getBackgroundWork = (id: string | null | undefined) => (
        id && working.has(id) ? { count: 1, answering: true } : { count: 0, answering: false }
      );
      await manager.restoreState(saved);
      await settle();

      working.add('conv-2');
      const item = manager.getThreadItems().find(candidate => candidate.id === 'tab-2')!;

      expect(manager.getTab('tab-2')!.projectionDeferred).toBe(true);
      expect(item.state).toBe('working');
      expect(item.background).toBe(true);
      // And it is not offered for closing while it works.
      expect(item.canClose).toBe(false);
    });
  });

  it('fails the duplicate, rather than answering as if the tab limit was reached, when a tab restored unread cannot be loaded', async () => {
    const { manager, plugin } = setup({ failingLoads: ['conv-2'] });
    await manager.restoreState(saved);
    await settle();

    // `null` is what the view reads as "no room for another tab".
    await expect(manager.duplicateTab('tab-2')).rejects.toThrow();
    expect(plugin.createConversation).not.toHaveBeenCalled();
    expect(manager.getTabCount()).toBe(6);
  });
});
