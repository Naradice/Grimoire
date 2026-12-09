import { createHash } from 'node:crypto';

import { GrimoireMcpServer } from '@/core/mcp/GrimoireMcpServer';
import type { ManagedMcpServer } from '@/core/types';
import type { AcpContentBlock } from '@/providers/acp/types';
import {
  GeminiExecutionRequests,
  type GeminiInvocationEnvironment,
} from '@/providers/gemini/execution/GeminiExecutionRequests';

/**
 * The three reference spaces one Gemini turn passes through.
 *
 * The kernel is never handed a prompt, a command line or an environment — it
 * carries opaque references and hands them back when it dispatches, spawns and
 * configures. What this store must get right is that the reference given back
 * resolves to the same turn, and that nothing outlives the turn it belonged to.
 */
describe('GeminiExecutionRequests', () => {
  const prompt: readonly AcpContentBlock[] = [{ type: 'text', text: 'Reply with exactly: ok' }];

  function createStore(overrides: Partial<GeminiInvocationEnvironment> = {}): {
    store: GeminiExecutionRequests;
    launches: number;
  } {
    let launches = 0;
    let next = 0;
    const store = new GeminiExecutionRequests(
      () => `ref-${++next}`,
      async () => {
        launches += 1;
        return {
          executable: '/usr/local/bin/gemini',
          cwd: '/vault',
          environment: { GEMINI_API_KEY: 'redacted' },
          launchKey: 'launch-key-1',
          mcpServers: [] as readonly ManagedMcpServer[],
          ...overrides,
        };
      },
    );
    return { store, get launches() { return launches; } };
  }

  it('resolves a turn into the launch and the prompt the backend dispatches', async () => {
    const { store } = createStore();
    const requestRef = store.reference({
      prompt,
      messageId: 'message-1',
      dynamic: { modeId: 'plan', modelId: 'gemini-2.5-pro' },
    });

    const invocation = await store.resolve(requestRef);

    expect(invocation).toEqual({
      startupRef: expect.any(String),
      restartFingerprint: createHash('sha256').update('launch-key-1').digest('hex'),
      cwd: '/vault',
      prompt: [...prompt],
      mcpServers: [],
      messageId: 'message-1',
      dynamicRef: expect.any(String),
    });
    await expect(store.resolveLaunch(invocation.startupRef)).resolves.toEqual({
      executable: '/usr/local/bin/gemini',
      // A flag rather than a subcommand: the recorded handshake is
      // `gemini --acp`, and that is what separates this wave from the four
      // before it.
      arguments: ['--acp'],
      cwd: '/vault',
      environment: { GEMINI_API_KEY: 'redacted' },
    });
    await expect(store.resolveDynamic(invocation.dynamicRef ?? '')).resolves.toEqual({
      modeId: 'plan',
      modelId: 'gemini-2.5-pro',
    });
  });

  it('includes a turn\'s external folders in the launch and restarts for them', async () => {
    const { store } = createStore();

    const without = await store.resolve(store.reference({ prompt }));
    const withRepo = await store.resolve(store.reference({
      prompt,
      // The CLI splits a value at commas, so such a folder cannot be named.
      externalDirectories: ['/repo/api', '/repo/a,b', '/repo/web'],
    }));
    const launch = await store.resolveLaunch(withRepo.startupRef);

    expect(launch.arguments).toEqual([
      '--acp',
      '--include-directories', '/repo/api',
      '--include-directories', '/repo/web',
    ]);
    expect(withRepo.restartFingerprint).not.toBe(without.restartFingerprint);
  });

  it('mints no dynamic reference for a turn that configures nothing', async () => {
    const { store } = createStore();

    const invocation = await store.resolve(store.reference({ prompt }));

    expect(invocation.dynamicRef).toBeUndefined();
    expect(invocation.messageId).toBeUndefined();
  });

  it('holds a prompt no longer than the dispatch that needed it', async () => {
    const { store } = createStore();
    const requestRef = store.reference({ prompt });

    await store.resolve(requestRef);

    // Retention nobody asked for, of the most sensitive thing this handles.
    await expect(store.resolve(requestRef)).rejects.toThrow('Unknown Gemini request reference.');
  });

  it('refuses a reference it never minted rather than guessing', async () => {
    const { store } = createStore();

    await expect(store.resolve('ref-nonsense'))
      .rejects.toThrow('Unknown Gemini request reference.');
    await expect(store.resolveLaunch('ref-nonsense'))
      .rejects.toThrow('Unknown Gemini startup reference.');
    await expect(store.resolveDynamic('ref-nonsense'))
      .rejects.toThrow('Unknown Gemini dynamic configuration reference.');
  });

  it('holds a launch that belongs to no turn', async () => {
    const { store } = createStore();

    // The metadata session: an isolated process opened to ask what models and
    // commands exist, which has no prompt behind it to resolve into one.
    const startupRef = store.referenceLaunch({
      executable: '/usr/local/bin/gemini',
      arguments: ['--acp'],
      cwd: '/vault',
      environment: {},
    });

    await expect(store.resolveLaunch(startupRef)).resolves.toEqual(expect.objectContaining({
      arguments: ['--acp'],
    }));
  });

  it('restarts the process when the launch key changes, and not when it does not', async () => {
    const { store } = createStore();
    const first = await store.resolve(store.reference({ prompt }));
    const second = await store.resolve(store.reference({ prompt }));
    const { store: other } = createStore({ launchKey: 'launch-key-2' });
    const third = await other.resolve(other.reference({ prompt }));

    expect(second.restartFingerprint).toBe(first.restartFingerprint);
    expect(third.restartFingerprint).not.toBe(first.restartFingerprint);
    // Hashed rather than carried: the launch key holds the environment text and
    // the system prompt key, and the fingerprint travels into a control record.
    expect(third.restartFingerprint).not.toContain('launch-key-2');
  });

  it('stays bounded when turns are composed and never dispatched', () => {
    let next = 0;
    const store = new GeminiExecutionRequests(
      () => `ref-${++next}`,
      async () => ({
        executable: '/usr/local/bin/gemini',
        cwd: '/vault',
        environment: {},
        launchKey: 'launch-key-1',
        mcpServers: [],
      }),
      2,
    );
    const first = store.reference({ prompt });
    store.reference({ prompt });
    store.reference({ prompt });

    // An unbounded map of prompts is a leak; the oldest goes first.
    return expect(store.resolve(first)).rejects.toThrow('Unknown Gemini request reference.');
  });

  it('drops everything it is holding when the composition goes away', async () => {
    const { store } = createStore();
    const requestRef = store.reference({ prompt });
    const startupRef = store.referenceLaunch({
      executable: '/usr/local/bin/gemini',
      arguments: ['--acp'],
      cwd: '/vault',
      environment: {},
    });

    store.dispose();

    await expect(store.resolve(requestRef)).rejects.toThrow('Unknown Gemini request reference.');
    await expect(store.resolveLaunch(startupRef)).rejects.toThrow('Unknown Gemini startup reference.');
  });

  it('injects grimoire MCP server when capabilities are present and affects fingerprint', async () => {
    const mockMcpServer = {
      start: jest.fn().mockResolvedValue(undefined),
      registerSession: jest.fn().mockReturnValue(jest.fn()),
      getMcpServerConfig: jest.fn().mockReturnValue({
        type: 'stdio' as const,
        name: 'grimoire',
        command: 'node',
        args: ['proxy.cjs', 'http://127.0.0.1:12345/mcp'],
        env: [],
      }),
    };

    const { store } = createStore({
      grimoireMcpServer: mockMcpServer as unknown as GrimoireMcpServer,
    });

    const withoutCaps = await store.resolve(store.reference({ prompt }));
    expect(withoutCaps.mcpServers).toEqual([]);

    const withCaps = await store.resolve(store.reference({
      prompt,
      capabilities: {
        threadSpawner: jest.fn(),
        humanAsker: { ask: jest.fn(), withdraw: jest.fn(), clarify: jest.fn() },
      },
    }));

    expect(mockMcpServer.start).toHaveBeenCalled();
    expect(mockMcpServer.registerSession).toHaveBeenCalled();
    expect(withCaps.mcpServers).toEqual([
      expect.objectContaining({
        name: 'grimoire',
        type: 'stdio',
      }),
    ]);
    expect(withCaps.restartFingerprint).not.toBe(withoutCaps.restartFingerprint);
  });
  it('runs the turn without the Grimoire tools when the local server cannot start (T-115)', async () => {
    const mockMcpServer = {
      start: jest.fn().mockRejectedValue(new Error('EACCES')),
      registerSession: jest.fn().mockReturnValue(jest.fn()),
      getMcpServerConfig: jest.fn(),
    };
    const { store } = createStore({
      grimoireMcpServer: mockMcpServer as unknown as GrimoireMcpServer,
    });

    const invocation = await store.resolve(store.reference({
      prompt,
      capabilities: { humanAsker: { ask: jest.fn(), withdraw: jest.fn(), clarify: jest.fn() } },
    }));

    expect(invocation.mcpServers).toEqual([]);
    expect(JSON.stringify(invocation.prompt)).not.toContain('Grimoire In-Vault MCP Tools');
    expect(mockMcpServer.registerSession).not.toHaveBeenCalled();
  });

  describe('a folder Gemini CLI does not trust (T-127)', () => {
    function relay() {
      return {
        start: jest.fn().mockResolvedValue(undefined),
        registerSession: jest.fn().mockReturnValue(jest.fn()),
        getMcpServerConfig: jest.fn().mockReturnValue({
          type: 'stdio' as const,
          name: 'grimoire',
          command: 'node',
          args: ['proxy.cjs', 'http://127.0.0.1:12345/mcp'],
          env: [],
        }),
      };
    }
    const capabilities = { humanAsker: { ask: jest.fn(), withdraw: jest.fn(), clarify: jest.fn() } };

    it('offers no relay and does not describe tools the CLI will not start', async () => {
      const server = relay();
      const { store } = createStore({
        grimoireMcpServer: server as unknown as GrimoireMcpServer,
        stdioMcpTrust: 'untrusted',
      });

      const invocation = await store.resolve(store.reference({ prompt, capabilities }));

      expect(invocation.mcpServers).toEqual([]);
      expect(server.start).not.toHaveBeenCalled();
      expect(server.registerSession).not.toHaveBeenCalled();
      const text = JSON.stringify(invocation.prompt);
      expect(text).not.toContain('Grimoire In-Vault MCP Tools');
      expect(text).toContain('Grimoire tools unavailable');
      expect(text).toContain('ask_human');
    });

    it('restarts the process once the folder becomes trusted', async () => {
      const untrusted = createStore({
        grimoireMcpServer: relay() as unknown as GrimoireMcpServer,
        stdioMcpTrust: 'untrusted',
      }).store;
      const trusted = createStore({
        grimoireMcpServer: relay() as unknown as GrimoireMcpServer,
        stdioMcpTrust: 'trusted',
      }).store;
      const before = await untrusted.resolve(untrusted.reference({ prompt, capabilities }));
      const after = await trusted.resolve(trusted.reference({ prompt, capabilities }));
      expect(after.restartFingerprint).not.toBe(before.restartFingerprint);
      expect(after.mcpServers).toEqual([expect.objectContaining({ name: 'grimoire' })]);
    });

    it('offers the relay when the trust is unknown, and says what to tell the person if the tools are missing (T-129)', async () => {
      const server = relay();
      const { store } = createStore({
        grimoireMcpServer: server as unknown as GrimoireMcpServer,
        stdioMcpTrust: 'unknown',
      });

      const invocation = await store.resolve(store.reference({ prompt, capabilities }));

      expect(invocation.mcpServers).toEqual([expect.objectContaining({ name: 'grimoire' })]);
      const text = JSON.stringify(invocation.prompt);
      expect(text).toContain('Grimoire In-Vault MCP Tools');
      expect(text).not.toContain('Grimoire tools unavailable');
      expect(text).toContain('not in your own list of functions');
      expect(text).toContain('does not trust this folder');
    });

    it('keeps the plain tool text where the folder is trusted (T-129)', async () => {
      const { store } = createStore({
        grimoireMcpServer: relay() as unknown as GrimoireMcpServer,
        stdioMcpTrust: 'trusted',
      });
      const invocation = await store.resolve(store.reference({ prompt, capabilities }));
      expect(JSON.stringify(invocation.prompt)).not.toContain('not in your own list of functions');
    });

    it('restarts the process when an unknown trust becomes known (T-129)', async () => {
      const fingerprint = async (stdioMcpTrust?: 'trusted' | 'untrusted' | 'unknown') => {
        const { store } = createStore({
          grimoireMcpServer: relay() as unknown as GrimoireMcpServer,
          ...(stdioMcpTrust ? { stdioMcpTrust } : {}),
        });
        return (await store.resolve(store.reference({ prompt, capabilities }))).restartFingerprint;
      };
      const unknown = await fingerprint('unknown');
      expect(unknown).toBe(await fingerprint('unknown'));
      expect(unknown).not.toBe(await fingerprint('trusted'));
      expect(unknown).not.toBe(await fingerprint('untrusted'));
      // A trusted folder keeps the fingerprint it had before trust was read.
      expect(await fingerprint('trusted')).toBe(await fingerprint());
    });
  });

  it('tells the model the tools are unavailable when the local server cannot start (T-127)', async () => {
    const { store } = createStore({
      grimoireMcpServer: {
        start: jest.fn().mockRejectedValue(new Error('EACCES')),
        registerSession: jest.fn(),
        getMcpServerConfig: jest.fn(),
      } as unknown as GrimoireMcpServer,
    });
    const invocation = await store.resolve(store.reference({
      prompt,
      capabilities: { humanAsker: { ask: jest.fn(), withdraw: jest.fn(), clarify: jest.fn() } },
    }));
    expect(JSON.stringify(invocation.prompt)).toContain('Grimoire tools unavailable');
  });

  it('keeps one session release per conversation, not one per turn (T-115)', async () => {
    const releases: jest.Mock[] = [];
    const mockMcpServer = {
      start: jest.fn().mockResolvedValue(undefined),
      registerSession: jest.fn(() => {
        const release = jest.fn();
        releases.push(release);
        return release;
      }),
      getMcpServerConfig: jest.fn().mockReturnValue({
        type: 'stdio' as const, name: 'grimoire', command: 'node', args: ['p.cjs', 'u'], env: [],
      }),
    };
    const { store } = createStore({
      grimoireMcpServer: mockMcpServer as unknown as GrimoireMcpServer,
    });
    const capabilities = { humanAsker: { ask: jest.fn(), withdraw: jest.fn(), clarify: jest.fn() } };
    for (let turn = 0; turn < 3; turn += 1) {
      await store.resolve(store.reference({ prompt, capabilities, scopeKey: 'conv-1' }));
    }
    store.dispose();
    // Only the live registration is released at dispose; the earlier ones were replaced.
    expect(releases.map(release => release.mock.calls.length)).toEqual([0, 0, 1]);
  });

  describe("releasing a closed tab's tools (T-118)", () => {
    let server: GrimoireMcpServer;
    beforeEach(() => { server = new GrimoireMcpServer(); });
    afterEach(async () => { await server.dispose(); });

    const asker = () => ({ humanAsker: { ask: jest.fn(), withdraw: jest.fn(), clarify: jest.fn() } });

    it('drops the session of a tab that closed', async () => {
      const { store } = createStore({ grimoireMcpServer: server });
      await store.resolve(store.reference({ prompt, capabilities: asker(), scopeKey: 'conv-1', scopeOwner: 'tab-1' }));
      expect(server.hasSession('conv-1')).toBe(true);

      store.releaseOwner('tab-1');
      expect(server.hasSession('conv-1')).toBe(false);
    });

    it("keeps a reopened conversation and other conversations when a closed tab's release comes late", async () => {
      const { store } = createStore({ grimoireMcpServer: server });
      await store.resolve(store.reference({ prompt, capabilities: asker(), scopeKey: 'conv-1', scopeOwner: 'tab-1' }));
      await store.resolve(store.reference({ prompt, capabilities: asker(), scopeKey: 'conv-2', scopeOwner: 'tab-2' }));
      // The same conversation opened again in a new tab before the old one's cleanup ran.
      await store.resolve(store.reference({ prompt, capabilities: asker(), scopeKey: 'conv-1', scopeOwner: 'tab-3' }));

      store.releaseOwner('tab-1');
      expect(server.hasSession('conv-1')).toBe(true);
      expect(server.hasSession('conv-2')).toBe(true);

      store.releaseOwner('tab-3');
      expect(server.hasSession('conv-1')).toBe(false);
      expect(server.hasSession('conv-2')).toBe(true);
    });

    it("releases every key a tab registered under, its first turn's and its conversation's", async () => {
      const { store } = createStore({ grimoireMcpServer: server });
      await store.resolve(store.reference({ prompt, capabilities: asker(), scopeKey: 'geminitab-1', scopeOwner: 'geminitab-1' }));
      await store.resolve(store.reference({ prompt, capabilities: asker(), scopeKey: 'conv-9', scopeOwner: 'geminitab-1' }));

      store.releaseOwner('geminitab-1');
      expect(server.hasSession('geminitab-1')).toBe(false);
      expect(server.hasSession('conv-9')).toBe(false);
    });

    it('registers nothing for a tab that closed while its turn was being prepared (T-122)', async () => {
      const realStart = server.start.bind(server);
      let closeTab: () => void = () => undefined;
      const { store } = createStore({ grimoireMcpServer: server });
      jest.spyOn(server, 'start').mockImplementation(async () => {
        await realStart();
        // The tab closes while `start()` is still being awaited.
        closeTab();
      });
      closeTab = () => store.releaseOwner('tab-1');

      const invocation = await store.resolve(store.reference({ prompt, capabilities: asker(), scopeKey: 'conv-1', scopeOwner: 'tab-1' }));
      expect(server.hasSession('conv-1')).toBe(false);
      expect(server.sessionCount).toBe(0);
      expect(invocation.mcpServers).toEqual([]);

      // Another tab is unaffected, and the conversation opened again gets its tools.
      closeTab = () => undefined;
      await store.resolve(store.reference({ prompt, capabilities: asker(), scopeKey: 'conv-1', scopeOwner: 'tab-2' }));
      expect(server.hasSession('conv-1')).toBe(true);
    });

    it('registers nothing for a tab that closed before its turn was resolved (T-122)', async () => {
      const { store } = createStore({ grimoireMcpServer: server });
      const ref = store.reference({ prompt, capabilities: asker(), scopeKey: 'conv-1', scopeOwner: 'tab-1' });
      store.releaseOwner('tab-1');
      await store.resolve(ref);
      expect(server.sessionCount).toBe(0);
    });
  });
});
