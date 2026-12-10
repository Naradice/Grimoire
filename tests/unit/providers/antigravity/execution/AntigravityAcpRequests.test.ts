import { GrimoireMcpServer } from '@/core/mcp/GrimoireMcpServer';
import type { GrimoireToolCapabilities } from '@/core/mcp/grimoireToolDefinitions';
import {
  type AntigravityAcpEnvironment,
  AntigravityAcpRequests,
} from '@/providers/antigravity/execution/AntigravityAcpRequests';
import {
  type AntigravityRequest,
  AntigravityRequestStore,
} from '@/providers/antigravity/execution/AntigravityRequestStore';

describe('AntigravityAcpRequests Grimoire MCP tool integration', () => {
  function baseEnvironment(overrides: Partial<AntigravityAcpEnvironment> = {}): AntigravityAcpEnvironment {
    return {
      command: '/usr/local/bin/agy',
      cwd: '/vault',
      environment: { PATH: '/usr/local/bin' },
      permissionMode: 'normal',
      ...overrides,
    };
  }

  function createRequests(envOverrides: Partial<AntigravityAcpEnvironment> = {}) {
    let sequence = 0;
    const store = new AntigravityRequestStore(() => `agyreq-${++sequence}`);
    const acpRequests = new AntigravityAcpRequests(
      store,
      async () => baseEnvironment(envOverrides),
      async prompt => prompt,
    );
    return { store, acpRequests };
  }

  function request(overrides: Partial<AntigravityRequest> = {}): AntigravityRequest {
    return {
      owner: 'agytab-1',
      prompt: 'Coordinate the work.',
      acpPrompt: 'Coordinate the work.',
      model: null,
      ...overrides,
    };
  }

  function allCapabilities(): GrimoireToolCapabilities {
    return {
      threadSpawner: jest.fn(),
      threadCloser: jest.fn(),
      humanAsker: { ask: jest.fn(), withdraw: jest.fn(), clarify: jest.fn() },
      childInboxReader: jest.fn(),
    };
  }

  it('starts GrimoireMcpServer, registers session, passes stdio relay to ACP, and injects tool instructions', async () => {
    const server = new GrimoireMcpServer();
    try {
      const { store, acpRequests } = createRequests({ grimoireMcpServer: server });
      const ref = store.reference(request({
        capabilities: allCapabilities(),
        scopeKey: 'conv-1',
        scopeOwner: 'agytab-1',
      }));

      const invocation = await acpRequests.resolve(ref);

      expect(server.isRunning).toBe(true);
      expect(server.hasSession('conv-1')).toBe(true);
      expect(invocation.mcpServers).toEqual([
        expect.objectContaining({
          type: 'stdio',
          name: 'grimoire',
          env: [],
        }),
      ]);
      const text = invocation.prompt
        .flatMap(block => block.type === 'text' ? [block.text] : [])
        .join('\n');
      expect(text).toContain('[Grimoire In-Vault MCP Tools]');
      expect(text).toContain('start_thread');
      expect(text).toContain('close_thread');
      expect(text).toContain('ask_human');
      expect(text).toContain('withdraw_human_request');
      expect(text).toContain('clarify_human_request');
      expect(text).toContain('inbox_status');
      acpRequests.dispose();
    } finally {
      await server.dispose();
    }
  });

  it('keeps mcpServers empty and does not start GrimoireMcpServer when no capabilities are present', async () => {
    const mockServer = {
      start: jest.fn().mockResolvedValue(undefined),
      registerSession: jest.fn(),
      getMcpServerConfig: jest.fn(),
    } as unknown as GrimoireMcpServer;
    const { store, acpRequests } = createRequests({ grimoireMcpServer: mockServer });

    const invocation = await acpRequests.resolve(store.reference(request()));

    expect(invocation.mcpServers).toEqual([]);
    expect(mockServer.start).not.toHaveBeenCalled();
    expect(mockServer.registerSession).not.toHaveBeenCalled();
    const text = invocation.prompt
      .flatMap(block => block.type === 'text' ? [block.text] : [])
      .join('\n');
    expect(text).not.toContain('[Grimoire In-Vault MCP Tools]');
    expect(text).not.toContain('[Grimoire tools unavailable]');
  });

  it('continues without tools and injects unavailable notice when GrimoireMcpServer fails to start', async () => {
    const mockServer = {
      start: jest.fn().mockRejectedValue(new Error('EACCES')),
      registerSession: jest.fn(),
      getMcpServerConfig: jest.fn(),
    } as unknown as GrimoireMcpServer;
    const { store, acpRequests } = createRequests({ grimoireMcpServer: mockServer });

    const invocation = await acpRequests.resolve(store.reference(request({
      capabilities: {
        humanAsker: { ask: jest.fn(), withdraw: jest.fn(), clarify: jest.fn() },
        threadSpawner: jest.fn(),
      },
      scopeKey: 'conv-1',
      scopeOwner: 'agytab-1',
    })));

    expect(invocation.mcpServers).toEqual([]);
    expect(mockServer.registerSession).not.toHaveBeenCalled();
    const text = invocation.prompt
      .flatMap(block => block.type === 'text' ? [block.text] : [])
      .join('\n');
    expect(text).toContain('[Grimoire tools unavailable]');
    expect(text).toContain('ask_human');
    expect(text).toContain('start_thread');
    expect(text).not.toContain('[Grimoire In-Vault MCP Tools]');
  });

  it('changes restartFingerprint when Grimoire tool capabilities change', async () => {
    const server = new GrimoireMcpServer();
    try {
      const { store, acpRequests } = createRequests({ grimoireMcpServer: server });

      const none = await acpRequests.resolve(store.reference(request()));
      const inboxOnly = await acpRequests.resolve(store.reference(request({
        capabilities: {
          humanAsker: { ask: jest.fn(), withdraw: jest.fn(), clarify: jest.fn() },
        },
        scopeKey: 'conv-1',
        scopeOwner: 'agytab-1',
      })));
      const inboxAndThreads = await acpRequests.resolve(store.reference(request({
        capabilities: allCapabilities(),
        scopeKey: 'conv-1',
        scopeOwner: 'agytab-1',
      })));
      const sameAgain = await acpRequests.resolve(store.reference(request({
        capabilities: allCapabilities(),
        scopeKey: 'conv-1',
        scopeOwner: 'agytab-1',
      })));

      expect(inboxOnly.restartFingerprint).not.toBe(none.restartFingerprint);
      expect(inboxAndThreads.restartFingerprint).not.toBe(inboxOnly.restartFingerprint);
      expect(sameAgain.restartFingerprint).toBe(inboxAndThreads.restartFingerprint);
      acpRequests.dispose();
    } finally {
      await server.dispose();
    }
  });

  describe('releasing tool registrations on tab close and dispose', () => {
    let server: GrimoireMcpServer;

    beforeEach(() => {
      server = new GrimoireMcpServer();
    });

    afterEach(async () => {
      await server.dispose();
    });

    const asker = (): GrimoireToolCapabilities => ({
      humanAsker: { ask: jest.fn(), withdraw: jest.fn(), clarify: jest.fn() },
    });

    it('drops a closed tab session without disturbing a reopened conversation or other tabs', async () => {
      const { store, acpRequests } = createRequests({ grimoireMcpServer: server });

      await acpRequests.resolve(store.reference(request({
        capabilities: asker(),
        scopeKey: 'conv-1',
        scopeOwner: 'tab-1',
      })));
      await acpRequests.resolve(store.reference(request({
        capabilities: asker(),
        scopeKey: 'conv-2',
        scopeOwner: 'tab-2',
      })));
      // Same conversation reopened in a new tab before the old tab's cleanup runs.
      await acpRequests.resolve(store.reference(request({
        capabilities: asker(),
        scopeKey: 'conv-1',
        scopeOwner: 'tab-3',
      })));

      acpRequests.releaseOwner('tab-1');
      expect(server.hasSession('conv-1')).toBe(true);
      expect(server.hasSession('conv-2')).toBe(true);

      acpRequests.releaseOwner('tab-3');
      expect(server.hasSession('conv-1')).toBe(false);
      expect(server.hasSession('conv-2')).toBe(true);

      acpRequests.dispose();
      expect(server.hasSession('conv-2')).toBe(false);
    });

    it('registers nothing when the tab closes while GrimoireMcpServer.start() is still pending', async () => {
      const realStart = server.start.bind(server);
      let closeTab: () => void = () => undefined;
      const { store, acpRequests } = createRequests({ grimoireMcpServer: server });
      jest.spyOn(server, 'start').mockImplementation(async () => {
        await realStart();
        closeTab();
      });
      closeTab = () => acpRequests.releaseOwner('tab-1');

      const invocation = await acpRequests.resolve(store.reference(request({
        capabilities: asker(),
        scopeKey: 'conv-1',
        scopeOwner: 'tab-1',
      })));

      expect(server.hasSession('conv-1')).toBe(false);
      expect(server.sessionCount).toBe(0);
      expect(invocation.mcpServers).toEqual([]);

      // Reopening in a new tab works normally.
      closeTab = () => undefined;
      await acpRequests.resolve(store.reference(request({
        capabilities: asker(),
        scopeKey: 'conv-1',
        scopeOwner: 'tab-2',
      })));
      expect(server.hasSession('conv-1')).toBe(true);
      acpRequests.dispose();
    });

    it('registers nothing when dispose() runs while GrimoireMcpServer.start() is still pending', async () => {
      const realStart = server.start.bind(server);
      const { store, acpRequests } = createRequests({ grimoireMcpServer: server });
      jest.spyOn(server, 'start').mockImplementation(async () => {
        await realStart();
        acpRequests.dispose();
      });

      const invocation = await acpRequests.resolve(store.reference(request({
        capabilities: asker(),
        scopeKey: 'conv-1',
        scopeOwner: 'tab-1',
      })));

      expect(server.hasSession('conv-1')).toBe(false);
      expect(server.sessionCount).toBe(0);
      expect(invocation.mcpServers).toEqual([]);
    });
  });
});
