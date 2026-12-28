import '@/providers';

import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';

import { TestDurableStorage } from '@test/unit/core/persistence/TestDurableStorage';

import { CoreChatExecution, type CoreWokenAnswer, type CoreWorkingRun } from '@/app/execution/core/CoreChatExecution';
import { ExecutionKernelHost } from '@/app/execution/ExecutionKernelHost';
import type { CoreBackendClient } from '@/core/next/CoreExecutionBackend';
import { CoreHttpError, type CoreInboxQuestion, type CoreThreadBackground,CoreTimeoutError } from '@/core/next/CoreHttpClient';
import type { ExecutionInteractionCallbacks } from '@/core/runtime/execution/ExecutionChatRuntimeAdapter';
import type { StreamChunk } from '@/core/types';
import { antigravityProviderModule } from '@/providers/antigravity/AntigravityProviderModule';
import { claudeProviderModule } from '@/providers/claude/ClaudeProviderModule';

/** A Core that asks for one approval, then finishes once it has been answered. */
function fakeCore(asked: Partial<CoreInboxQuestion> = {}) {
  let answer: string | null = null;
  const started: Parameters<CoreBackendClient['startRun']>[] = [];
  const question = (): CoreInboxQuestion => ({
    externalId: 'local-1',
    threadId: started[0][0],
    question: 'Allow Write?',
    answer,
    revision: answer ? 2 : 1,
    status: answer ? 'answered' : 'open',
    runId: 'core-run-1',
    kind: 'approval',
    options: [{ id: 'allow', label: 'Allow once' }, { id: 'deny', label: 'Deny' }],
    ...asked,
  });
  const client: CoreBackendClient = {
    createThread: async () => ({ id: 'thread' }),
    withdrawRun: async () => ({ runId: null }),
    startRun: async (...args) => {
      started.push(args);
      return { thread: { id: args[0] }, run: { id: 'core-run-1', threadId: args[0] } };
    },
    getRun: async () => ({
      thread: { id: started[0][0] },
      status: answer ? 'completed' : 'running',
      run: {
        id: 'core-run-1',
        threadId: started[0][0],
        sessionId: 'native-1',
        outputText: answer ? `decision:${answer}` : '',
      },
    }) as never,
    cancelRun: async () => ({}) as never,
    listInboxQuestions: async () => [question()],
    answerInboxQuestion: async (_thread, _id, input) => {
      answer = input.answer;
      return question();
    },
    getThreadBackground: async () => ({ sessions: [], runs: [] }),
    stopBackgroundTask: async () => {},
    describeGrimoireTools: async () => ({ key: 'k', servesTools: false }),
  };
  return { client, started };
}

async function createRuntime(
  client: CoreBackendClient,
  permissionMode = 'normal',
  plugin: Record<string, unknown> = {},
  provider: 'claude' | 'antigravity' = 'claude',
) {
  const module = provider === 'antigravity' ? antigravityProviderModule : claudeProviderModule;
  const host = new ExecutionKernelHost({
    storage: new TestDurableStorage(),
    scheduler: { setTimeout: () => undefined, clearTimeout: () => undefined },
    reportShutdownFailure: () => {},
  });
  const chat = new CoreChatExecution({
    plugin: { settings: { permissionMode }, recordDebugLog: () => {}, ...plugin } as never,
    registry: host.registry,
    providerId: provider,
    descriptor: module.execution.descriptor,
    capabilities: module.capabilities,
    connection: async () => ({ baseUrl: 'http://127.0.0.1:1', token: 'token' }),
    client: () => client,
    followPollMs: 10,
  });
  host.registerBackend(chat.createBackendRegistration());
  await host.start();
  return { host, chat, runtime: chat.createRuntime() };
}

async function collect(chunks: AsyncIterable<StreamChunk>): Promise<StreamChunk[]> {
  const seen: StreamChunk[] = [];
  for await (const chunk of chunks) seen.push(chunk);
  return seen;
}

/** A Core that finishes every run at once, with a session of its own. */
function quickCore(contextUsage?: Record<string, number>, events?: unknown[], outputText = 'hello') {
  const started: Parameters<CoreBackendClient['startRun']>[] = [];
  const client: CoreBackendClient = {
    createThread: async () => ({ id: 'thread' }),
    withdrawRun: async () => ({ runId: null }),
    startRun: async (...args) => {
      started.push(args);
      return { thread: { id: args[0] }, run: { id: `core-run-${started.length}`, threadId: args[0] } };
    },
    getRun: async id => ({
      thread: { id: 'thread' },
      status: 'completed',
      run: {
        id, threadId: 'thread', sessionId: 'native-1', outputText: id === 'core-run-1' ? outputText : '',
        ...(contextUsage ? { contextUsage } : {}),
        ...(events ? { events } : {}),
      },
    }) as never,
    cancelRun: async () => ({}) as never,
    listInboxQuestions: async () => [],
    answerInboxQuestion: async () => ({}) as never,
    getThreadBackground: async () => ({ sessions: [], runs: [] }),
    stopBackgroundTask: async () => {},
    describeGrimoireTools: async () => ({ key: 'k', servesTools: false }),
  };
  return { client, started };
}

describe('chat over Grimoire Core', () => {
  it('gives the reason where Core refuses to start a child thread', async () => {
    const spawnThread = jest.fn(async () => ({ refused: 'unavailable', message: 'Core\'s scheduler is off.' }));
    const { host, chat } = await createRuntime({ ...quickCore().client, spawnThread });

    await expect(chat.startChild({
      parentConversationId: 'conv-1', conversationId: 'conv-2', rolePath: 'roles/developer.md', title: 'T',
      message: 'Build it', projectId: undefined, model: undefined, reasoning: undefined, capabilities: undefined,
      origin: undefined, operationId: 'spawn-1',
    })).resolves.toEqual({ ok: false, reason: 'unavailable', message: 'Core\'s scheduler is off.' });

    expect(spawnThread).toHaveBeenCalledTimes(1);
    await host.dispose();
  });

  it('asks the chat for approval and returns the choice to the Core run', async () => {
    const core = fakeCore();
    const { host, runtime } = await createRuntime(core.client);
    const approval = jest.fn(async () => ({ type: 'select-option' as const, value: 'allow' }));
    runtime.installInteractions({ approval });

    const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'write it' }), [], { model: 'opus' }));

    expect(approval).toHaveBeenCalledWith('Grimoire Core', {}, 'Allow Write?', expect.anything());
    expect(chunks).toContainEqual(expect.objectContaining({ type: 'text', content: 'decision:allow' }));
    expect(core.started[0][1]).toMatchObject({ providerId: 'claude', permissionMode: 'approval_required', model: 'opus' });
    expect(runtime.getSessionId()).toBe('native-1');
    await runtime.cleanup();
    await host.dispose();
  });

  describe('plan mode', () => {
    const plan = { kind: 'plan' as const, question: '# Plan\n1. Do it', options: undefined };

    it('lets Claude plan, and keeps the other providers read-only', async () => {
      const claude = fakeCore(plan);
      const first = await createRuntime(claude.client, 'plan');
      first.runtime.installInteractions({ planDecision: async () => ({ type: 'approve' }) });
      await collect(first.runtime.query(first.runtime.prepareTurn({ text: 'plan it' }), [], {}));
      expect(claude.started[0][1]).toMatchObject({ permissionMode: 'plan' });
      await first.runtime.cleanup();
      await first.host.dispose();

      const other = quickCore();
      const second = await createRuntime(other.client, 'plan', {}, 'antigravity');
      await collect(second.runtime.query(second.runtime.prepareTurn({ text: 'plan it' }), [], {}));
      expect(other.started[0][1]).toMatchObject({ permissionMode: 'read_only' });
      await second.runtime.cleanup();
      await second.host.dispose();
    });

    it('shows the plan for approval and returns the mode the chat carries on in', async () => {
      const core = fakeCore(plan);
      const settings = { permissionMode: 'plan' };
      const { host, runtime } = await createRuntime(core.client, 'plan', { settings });
      const planDecision = jest.fn(async () => {
        // The chat leaves plan mode itself when a plan is approved.
        settings.permissionMode = 'full_access';
        return { type: 'approve' as const };
      });
      runtime.installInteractions({ planDecision });

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'plan it' }), [], {}));

      expect(planDecision).toHaveBeenCalledWith({ plan: '# Plan\n1. Do it' }, expect.anything());
      expect(chunks).toContainEqual(expect.objectContaining({ type: 'text', content: 'decision:approved:full_access' }));
      await runtime.cleanup();
      await host.dispose();
    });

    it('sends the plan back with the words the person gave', async () => {
      const core = fakeCore(plan);
      const { host, runtime } = await createRuntime(core.client, 'plan');
      runtime.installInteractions({ planDecision: async () => ({ type: 'feedback', text: 'Cover the tests too' }) });

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'plan it' }), [], {}));

      expect(chunks).toContainEqual(expect.objectContaining({ type: 'text', content: 'decision:feedback:Cover the tests too' }));
      await runtime.cleanup();
      await host.dispose();
    });
  });

  it('asks Core to confirm nothing only when the chat is on auto-approve', async () => {
    const core = fakeCore();
    const { host, runtime } = await createRuntime(core.client, 'full_access');
    runtime.installInteractions({ approval: async () => ({ type: 'select-option', value: 'allow' }) });

    await collect(runtime.query(runtime.prepareTurn({ text: 'run it' })));

    expect(core.started[0][1]).toMatchObject({ permissionMode: 'full_access' });
    await runtime.cleanup();
    await host.dispose();
  });

  describe('in a project', () => {
    let vault: string;
    const plugin = () => ({
      app: { vault: { adapter: { basePath: vault }, configDir: '.obsidian' } },
      settings: {
        permissionMode: 'normal',
        contextEngine: {
          projectWorkspaces: [{
            id: 'p1', name: '', workingFolder: 'Development/finance', vaultFolders: ['Development/policy'],
          }],
        },
      },
    });

    beforeEach(() => {
      vault = mkdtempSync(path.join(tmpdir(), 'grimoire-core-'));
      for (const folder of ['.claude', 'Development/finance', 'Development/policy']) {
        mkdirSync(path.join(vault, folder), { recursive: true });
      }
      writeFileSync(path.join(vault, '.claude', 'settings.json'), JSON.stringify({
        permissions: { deny: ['Read(./secret.md)'], ask: ['Bash(git push:*)'] },
      }));
    });
    afterEach(() => rmSync(vault, { recursive: true, force: true }));

    const run = async (projectId?: string) => {
      const core = fakeCore();
      const { host, runtime } = await createRuntime(core.client, 'normal', plugin());
      runtime.installInteractions({ approval: async () => ({ type: 'select-option', value: 'allow' }) });
      const chunks = await collect(runtime.query(
        runtime.prepareTurn({ text: 'hello' }), [], projectId ? { projectId } : {},
      ));
      await runtime.cleanup();
      await host.dispose();
      return { started: core.started, chunks };
    };

    it('tells Core the project folder and what the vault root forbids', async () => {
      const { started } = await run('p1');

      expect(started[0][1].project).toEqual({
        workingFolder: 'Development/finance',
        additionalFolders: ['Development/policy'],
        deny: [expect.stringMatching(/secret\.md\)$/)],
        ask: ['Bash(git push:*)'],
        rootMarker: '.obsidian',
      });
    });

    it('sends no project for a chat that is in none', async () => {
      const { started } = await run();

      expect(started[0][1]).not.toHaveProperty('project');
    });

    it('does not run at the vault root when the folder is gone', async () => {
      rmSync(path.join(vault, 'Development', 'finance'), { recursive: true });

      const { started, chunks } = await run('p1');

      expect(started).toEqual([]);
      expect(chunks).toContainEqual(expect.objectContaining({
        type: 'error', content: expect.stringContaining('Development/finance'),
      }));
    });
  });

  describe('showing what the provider did', () => {
    const payload = (kind: string, rest: Record<string, unknown>, seq: number, outputAt: number) => ({
      seq, outputAt, payload: { kind, ...rest },
    });

    it('draws tool calls, results and thinking between the words they came between', async () => {
      const core = quickCore(undefined, [
        payload('thinking', { content: 'hmm' }, 1, 7),
        payload('tool_use', { id: 't1', name: 'Edit', input: { file_path: 'a.md' } }, 2, 7),
        payload('tool_result', { id: 't1', content: 'ok', toolUseResult: { structuredPatch: [] } }, 3, 7),
        payload('tool_use', { id: 't2', name: 'Read', input: {}, subagentId: 'sub' }, 4, 12),
      ], 'before after');
      const { host, runtime } = await createRuntime(core.client, 'full_access');

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'hi' })));

      expect(chunks.map(chunk => chunk.type === 'text' ? chunk.content : chunk.type)).toEqual([
        'before ', 'thinking', 'tool_use', 'tool_result', 'after', 'tool_use',
      ]);
      expect(chunks).toContainEqual({ type: 'tool_use', id: 't1', name: 'Edit', input: { file_path: 'a.md' } });
      expect(chunks).toContainEqual({
        type: 'tool_result', id: 't1', content: 'ok', isError: false, toolUseResult: { structuredPatch: [] },
      });
      expect(chunks).toContainEqual({ type: 'tool_use', id: 't2', name: 'Read', input: {}, subagentId: 'sub' });
      await runtime.cleanup();
      await host.dispose();
    });

    it('folds Claude’s task calls into the one plan the panel draws', async () => {
      const core = quickCore(undefined, [
        payload('tool_use', { id: 'c1', name: 'TaskCreate', input: { subject: 'Write it' } }, 1, 0),
        payload('tool_result', { id: 'c1', content: 'created', toolUseResult: { task: { id: '1', subject: 'Write it' } } }, 2, 0),
      ]);
      const { host, runtime } = await createRuntime(core.client, 'full_access');

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'hi' })));

      expect(chunks).toContainEqual(expect.objectContaining({
        type: 'tool_use', id: 'claude-task-plan', name: 'TodoWrite',
        input: { todos: [expect.objectContaining({ content: 'Write it', status: 'pending' })] },
      }));
      await runtime.cleanup();
      await host.dispose();
    });

    it('asks only for the events it has not drawn', async () => {
      const core = quickCore(undefined, [payload('thinking', { content: 'hmm' }, 5, 0)]);
      const asked: Array<number | undefined> = [];
      const client = { ...core.client, getRun: async (id: string, after?: number) => {
        asked.push(after);
        const state = await core.client.getRun(id, after);
        // Running for the first reading, so the run is read again.
        return asked.length === 1 ? { ...state, status: 'running' } : { ...state, run: { ...state.run, events: [] } };
      } } as CoreBackendClient;
      const { host, runtime } = await createRuntime(client, 'full_access');

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'hi' })));

      expect(chunks.filter(chunk => chunk.type === 'thinking')).toHaveLength(1);
      expect(asked[0]).toBe(0);
      expect(asked[1]).toBe(5);
      await runtime.cleanup();
      await host.dispose();
    });
  });

  describe('showing how full the context is', () => {
    it('draws what Core reports against the model’s window', async () => {
      const core = quickCore({ contextTokens: 50_000, inputTokens: 10, cacheReadInputTokens: 49_990 });
      const { host, runtime } = await createRuntime(core.client, 'full_access');

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'hi' }), [], { model: 'opus' }));

      const usage = chunks.filter(chunk => chunk.type === 'usage');
      expect(usage).toHaveLength(1);
      expect(usage[0]).toMatchObject({ usage: { contextTokens: 50_000, percentage: 25, contextWindow: 200_000 } });
      await runtime.cleanup();
      await host.dispose();
    });

    it('trusts the window the provider names', async () => {
      const core = quickCore({ contextTokens: 100_000, contextWindow: 1_000_000 });
      const { host, runtime } = await createRuntime(core.client, 'full_access');

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'hi' })));

      expect(chunks).toContainEqual(expect.objectContaining({
        type: 'usage',
        usage: expect.objectContaining({ percentage: 10, contextWindow: 1_000_000, contextWindowIsAuthoritative: true }),
      }));
      await runtime.cleanup();
      await host.dispose();
    });

    it('says nothing when Core reports nothing', async () => {
      const core = quickCore();
      const { host, runtime } = await createRuntime(core.client, 'full_access');

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'hi' })));

      expect(chunks.some(chunk => chunk.type === 'usage')).toBe(false);
      await runtime.cleanup();
      await host.dispose();
    });
  });

  describe('carrying pictures', () => {
    const HASH = 'ab'.repeat(32);
    const stored = { id: 'i', name: 'shot.png', mediaType: 'image/png' as const, data: '', hash: HASH, size: 3, source: 'paste' as const };
    const attachments = (held: boolean) => ({
      storage: { attachments: {
        read: async () => (held ? new ArrayBuffer(3) : null),
        put: jest.fn(async () => ({ hash: HASH, mediaType: 'image/png', size: 3 })),
      } },
    });

    it('names each stored picture by its file, and sends no bytes', async () => {
      const core = quickCore();
      const { host, runtime } = await createRuntime(core.client, 'normal', attachments(true));

      await collect(runtime.query(runtime.prepareTurn({ text: 'look', images: [stored] })));

      expect(core.started[0][1].images).toEqual([{ file: `${HASH}.png` }]);
      expect(JSON.stringify(core.started[0][1])).not.toContain('"data"');
      await runtime.cleanup();
      await host.dispose();
    });

    it('stores a picture the store does not hold yet, then names it', async () => {
      const core = quickCore();
      const plugin = attachments(false);
      const { host, runtime } = await createRuntime(core.client, 'normal', plugin);

      await collect(runtime.query(runtime.prepareTurn({ text: 'look', images: [{ ...stored, data: 'AQID' }] })));

      expect(plugin.storage.attachments.put).toHaveBeenCalled();
      expect(core.started[0][1].images).toEqual([{ file: `${HASH}.png` }]);
      await runtime.cleanup();
      await host.dispose();
    });

    it('refuses a picture whose bytes are gone, in words, before Core is asked', async () => {
      const core = quickCore();
      const { host, runtime } = await createRuntime(core.client, 'normal', attachments(false));

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'look', images: [stored] })));

      expect(chunks).toContainEqual(expect.objectContaining({ type: 'error', content: expect.stringContaining('shot.png') }));
      expect(core.started).toHaveLength(0);
      await runtime.cleanup();
      await host.dispose();
    });

    it('sends none with a turn that has none, and none with a compaction', async () => {
      const core = quickCore();
      const { host, runtime } = await createRuntime(core.client);

      await collect(runtime.query(runtime.prepareTurn({ text: 'hi' })));

      expect(core.started[0][1]).not.toHaveProperty('images');
      await runtime.cleanup();
      await host.dispose();
    });

    it('tells a person plainly that Antigravity takes none', async () => {
      const core = quickCore();
      const { host, runtime } = await createRuntime(core.client, 'normal', attachments(true), 'antigravity');

      await expect(collect(runtime.query(runtime.prepareTurn({ text: 'look', images: [stored] }))))
        .rejects.toThrow('Antigravity');
      expect(core.started).toHaveLength(0);
      await runtime.cleanup();
      await host.dispose();
    });
  });

  describe('compacting by itself at a chosen size', () => {
    const chosen = (tokens: number) => ({ settings: { permissionMode: 'full_access', autoCompactTokens: { claude: tokens } } });

    it('asks the provider to compact at the size a person set', async () => {
      const core = quickCore();
      const { host, runtime } = await createRuntime(core.client, 'full_access', chosen(400_000));

      await collect(runtime.query(runtime.prepareTurn({ text: 'hi' })));

      expect(core.started[0][1].autoCompactTokens).toBe(400_000);
      await runtime.cleanup();
      await host.dispose();
    });

    it('leaves the provider its own default when nothing was set', async () => {
      const core = quickCore();
      const { host, runtime } = await createRuntime(core.client, 'full_access');

      await collect(runtime.query(runtime.prepareTurn({ text: 'hi' })));

      expect(core.started[0][1]).not.toHaveProperty('autoCompactTokens');
      await runtime.cleanup();
      await host.dispose();
    });

    it('holds Claude to the window it accepts', async () => {
      const core = quickCore();
      const { host, runtime } = await createRuntime(core.client, 'full_access', chosen(20_000));

      await collect(runtime.query(runtime.prepareTurn({ text: 'hi' })));

      expect(core.started[0][1].autoCompactTokens).toBe(100_000);
      await runtime.cleanup();
      await host.dispose();
    });

    it('draws the meter against that size, since that is where the conversation shrinks', async () => {
      const core = quickCore({ contextTokens: 200_000, contextWindow: 1_000_000 });
      const { host, runtime } = await createRuntime(core.client, 'full_access', chosen(400_000));

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'hi' })));

      expect(chunks).toContainEqual(expect.objectContaining({
        type: 'usage',
        usage: expect.objectContaining({ percentage: 50, contextWindow: 400_000, contextWindowIsAuthoritative: true }),
      }));
      await runtime.cleanup();
      await host.dispose();
    });
  });

  describe('choosing a command or skill', () => {
    it('sends it first in the prompt, so the provider expands it, with the context after it', async () => {
      const core = quickCore();
      const { host, runtime } = await createRuntime(core.client, 'full_access');
      await collect(runtime.query(runtime.prepareTurn({ text: '/hi there', currentNotePath: 'Note.md' })));
      expect(core.started[0][1].prompt.startsWith('/hi there')).toBe(true);
      await runtime.cleanup();
      await host.dispose();
    });

    it('does not put the earlier conversation in front of it when Core starts a new session', async () => {
      const core = quickCore();
      const { host, runtime } = await createRuntime(core.client, 'full_access');
      const history = [{ id: 'm1', role: 'user' as const, content: 'earlier', timestamp: 1 }];
      await collect(runtime.query(runtime.prepareTurn({ text: '/hi there' }), history));
      expect(core.started[0][1].prompt).toBe('/hi there');
      await runtime.cleanup();
      await host.dispose();
    });
  });

  describe('a session the provider no longer has', () => {
    const lostSecondRun = () => {
      const core = quickCore();
      const getRun = core.client.getRun;
      core.client.getRun = (async (id: string, ...rest: never[]) => {
        const state = await getRun(id, ...rest);
        return id === 'core-run-2'
          ? { ...state, status: 'failed', run: { ...state.run, errorMessage: 'No conversation found with session ID: native-1' } }
          : state;
      }) as never;
      return core;
    };
    const earlier = [
      { id: 'm1', role: 'user' as const, content: 'first question', timestamp: 1 },
      { id: 'm2', role: 'assistant' as const, content: 'first answer', timestamp: 2 },
    ];

    it('starts the turn again in a new session with the earlier messages in front', async () => {
      const core = lostSecondRun();
      const { host, runtime } = await createRuntime(core.client, 'full_access');
      await collect(runtime.query(runtime.prepareTurn({ text: 'first question' })));

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'and then?' }), earlier));

      expect(core.started).toHaveLength(3);
      expect(core.started[1][1].resumeSessionId).toBe('native-1');
      expect(core.started[2][1]).not.toHaveProperty('resumeSessionId');
      expect(core.started[2][1].prompt).toContain('first answer');
      expect(core.started[2][1].prompt).toContain('and then?');
      expect(core.started[2][1].operationId).not.toBe(core.started[1][1].operationId);
      expect(chunks).toContainEqual(expect.objectContaining({ type: 'notice' }));
      await runtime.cleanup();
      await host.dispose();
    });

    it('reports the failure when there is no earlier conversation to put in front', async () => {
      const core = lostSecondRun();
      const { host, runtime } = await createRuntime(core.client, 'full_access');
      await collect(runtime.query(runtime.prepareTurn({ text: 'first' })));

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'next' }), []));

      expect(chunks).toContainEqual(expect.objectContaining({ type: 'error' }));
      expect(core.started).toHaveLength(2);
      await runtime.cleanup();
      await host.dispose();
    });
  });

  describe('compacting the conversation', () => {
    it('sends /compact alone, marks the boundary, and replays no history', async () => {
      const core = quickCore();
      const { host, runtime } = await createRuntime(core.client, 'full_access');
      await collect(runtime.query(runtime.prepareTurn({ text: 'first' })));
      expect(runtime.getSessionId()).toBe('native-1');

      const turn = runtime.prepareTurn({
        text: '/compact', currentNotePath: 'Note.md', excludedFolders: ['Private'],
      });
      expect(turn.isCompact).toBe(true);
      const chunks = await collect(runtime.query(turn, [
        { id: 'm1', role: 'user', content: 'first', timestamp: 1 },
      ]));

      expect(core.started[1][1].prompt).toBe('/compact');
      expect(core.started[1][1].resumeSessionId).toBe('native-1');
      expect(chunks).toContainEqual({ type: 'context_compacted' });
      await runtime.cleanup();
      await host.dispose();
    });

    it('empties the meter, since the size left after compacting is not reported', async () => {
      const core = quickCore({ contextTokens: 300_000, contextWindow: 1_000_000 });
      const { host, runtime } = await createRuntime(core.client, 'full_access');
      await collect(runtime.query(runtime.prepareTurn({ text: 'first' })));

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: '/compact' })));

      const last = [...chunks].reverse().find(chunk => chunk.type === 'usage');
      expect(last).toEqual(expect.objectContaining({
        type: 'usage',
        usage: expect.objectContaining({ contextTokens: 0, percentage: 0, contextWindow: 1_000_000 }),
      }));
      expect(chunks.findIndex(chunk => chunk.type === 'context_compacted'))
        .toBeLessThan(chunks.indexOf(last!));
      await runtime.cleanup();
      await host.dispose();
    });

    it('does not spend a model turn compacting a conversation Core has not seen', async () => {
      const core = quickCore();
      const { host, runtime } = await createRuntime(core.client);
      await expect(collect(runtime.query(runtime.prepareTurn({ text: '/compact' }))))
        .rejects.toThrow('nothing to compact');
      expect(core.started).toHaveLength(0);
      await runtime.cleanup();
      await host.dispose();
    });
  });

  it('says why a run failed in Core’s words, without its secrets', async () => {
    const core = fakeCore();
    core.client.getRun = async () => ({
      status: 'failed',
      run: { id: 'core-run-1', errorMessage: 'You hit your usage limit.\nkey sk-abcdefgh12345678' },
    }) as never;
    const { host, runtime } = await createRuntime(core.client);

    const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'hello' })));

    expect(chunks).toContainEqual({
      type: 'error',
      content: 'You hit your usage limit. key [redacted-secret]',
    });
    await runtime.cleanup();
    await host.dispose();
  });

  it('fails the turn when Core refuses it, with no local fallback', async () => {
    const core = fakeCore();
    core.client.startRun = async () => { throw new CoreHttpError('refused', 403); };
    const { host, runtime } = await createRuntime(core.client);

    const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'hello' })));

    expect(chunks).toContainEqual(expect.objectContaining({ type: 'error' }));
    await runtime.cleanup();
    await host.dispose();
  });
});

describe('following what Grimoire Core does between turns', () => {
  const task = { sessionId: 'session-1', taskId: 'task-1' };

  function background(overrides: Partial<CoreThreadBackground> = {}): CoreThreadBackground {
    return { sessions: [], runs: [], ...overrides };
  }

  async function follow(client: CoreBackendClient, callbacks: ExecutionInteractionCallbacks = {}) {
    const { host, chat } = await createRuntime(client);
    const saved: CoreWokenAnswer[] = [];
    const shown: Array<{ count: number; stop: () => Promise<void> }> = [];
    const stop = chat.follow('conv-1', {
      saveAnswer: async answer => { saved.push(answer); return true; },
      showTasks: (count, stopTasks) => { shown.push({ count, stop: stopTasks }); },
      showWorking: () => {},
      callbacks: () => callbacks,
    });
    const end = async () => { stop(); await host.dispose(); };
    return { saved, shown, end };
  }

  async function until(done: () => boolean): Promise<void> {
    for (let i = 0; i < 400 && !done(); i += 1) {
      await new Promise(resolve => setTimeout(resolve, 10));
    }
    expect(done()).toBe(true);
  }

  it('saves each answer Core gave by itself once and offers to stop running tasks', async () => {
    const core = fakeCore();
    let state = background({ sessions: [{ id: task.sessionId, tasks: [{ taskId: task.taskId, status: 'running' }] }] });
    const stopped: string[][] = [];
    let reads = 0;
    core.client.getThreadBackground = async threadId => {
      expect(threadId).toBe('chat-conversation-conv-1');
      reads += 1;
      return state;
    };
    core.client.stopBackgroundTask = async (...args) => { stopped.push(args); state = background(); };
    const following = await follow(core.client);

    await until(() => following.shown.length === 1);
    expect(following.shown[0].count).toBe(1);
    await following.shown[0].stop();
    expect(stopped).toEqual([['session-1', 'task-1']]);

    state = background({ runs: [{ id: 'run-9', status: 'completed', output: 'It finished.', createdAtMs: 5 }] });
    await until(() => following.saved.length === 1);
    const seen = reads;
    await until(() => reads > seen + 1);

    expect(following.saved).toEqual([{ messageId: 'assistant-core-run-9', text: 'It finished.', occurredAt: 5 }]);
    expect(following.shown.at(-1)?.count).toBe(0);
    await following.end();
  });

  it('keeps a later answer back until the runs before it are drawn', async () => {
    const core = fakeCore();
    let reads = 0;
    core.client.getThreadBackground = async () => {
      reads += 1;
      return background({ runs: [
        { id: 'run-1', status: 'completed', output: 'Earlier.', createdAtMs: 1, source: 'a2a' },
        { id: 'run-2', status: 'completed', output: 'Later.', createdAtMs: 2 },
      ] });
    };
    const { host, chat } = await createRuntime(core.client);
    let drawn = false;
    const saved: string[] = [];
    const stop = chat.follow('conv-1', {
      observeRun: () => drawn,
      saveAnswer: async answer => { saved.push(answer.text); return true; },
      showTasks: () => {},
      showWorking: () => {},
      callbacks: () => ({}),
    });

    await until(() => reads > 2);
    expect(saved).toEqual([]);
    drawn = true;
    await until(() => saved.length === 1);

    stop();
    await host.dispose();
  });

  it('saves a later answer only once an earlier one has been saved', async () => {
    const core = fakeCore();
    core.client.getThreadBackground = async () => background({ runs: [
      { id: 'run-1', status: 'completed', output: 'Earlier.', createdAtMs: 1 },
      { id: 'run-2', status: 'completed', output: 'Later.', createdAtMs: 2 },
    ] });
    const { host, chat } = await createRuntime(core.client);
    const asked: string[] = [];
    const saved: string[] = [];
    const stop = chat.follow('conv-1', {
      saveAnswer: async answer => {
        asked.push(answer.text);
        if (asked.length < 3) return false;
        saved.push(answer.text);
        return true;
      },
      showTasks: () => {},
      showWorking: () => {},
      callbacks: () => ({}),
    });

    await until(() => saved.length === 2);
    expect(saved).toEqual(['Earlier.', 'Later.']);
    expect(asked).toEqual(['Earlier.', 'Earlier.', 'Earlier.', 'Later.']);

    stop();
    await host.dispose();
  });

  it('counts a stop as done when ending one task ended them all', async () => {
    const core = fakeCore();
    const tasks = [{ taskId: 'task-1', status: 'running' }, { taskId: 'task-2', status: 'running' }];
    let state = background({ sessions: [{ id: 'session-1', tasks }] });
    core.client.getThreadBackground = async () => state;
    core.client.stopBackgroundTask = async (_session, taskId) => {
      if (taskId !== 'task-1') throw new Error('not running');
      state = background();
    };
    const following = await follow(core.client);

    await until(() => following.shown.length === 1);
    await expect(following.shown[0].stop()).resolves.toBeUndefined();
    await following.end();
  });

  it('asks the chat what a woken turn wants approved', async () => {
    const core = fakeCore();
    await core.client.createThread();
    core.client.getThreadBackground = async () => background({
      runs: [{ id: 'core-run-1', status: 'running', output: '', createdAtMs: 1 }],
    });
    let answered: string | null = null;
    core.client.listInboxQuestions = async threadId => [{
      externalId: 'local-1', threadId, question: 'Allow Write?', answer: answered,
      revision: 1, status: answered ? 'answered' : 'open', runId: 'core-run-1', kind: 'approval',
      options: [{ id: 'allow', label: 'Allow once' }],
    }];
    core.client.answerInboxQuestion = async (_thread, _id, input) => {
      answered = input.answer;
      return {} as never;
    };
    const approval = jest.fn(async () => ({ type: 'select-option' as const, value: 'allow' }));
    const following = await follow(core.client, { approval });

    await until(() => answered === 'allow');

    expect(approval).toHaveBeenCalledTimes(1);
    await following.end();
  });

  it('waits for Core to finish its own turn before sending the next one', async () => {
    const core = fakeCore();
    const startRun = core.client.startRun;
    let refusals = 2;
    core.client.startRun = async (...args) => {
      if (refusals-- > 0) throw new CoreHttpError('busy', 409, { code: 'session_busy' });
      return startRun(...args);
    };
    const { host, runtime } = await createRuntime(core.client);
    runtime.installInteractions({ approval: async () => ({ type: 'select-option', value: 'allow' }) });

    const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'next' })));

    expect(chunks).toContainEqual(expect.objectContaining({ type: 'text', content: 'decision:allow' }));
    await runtime.cleanup();
    await host.dispose();
  }, 15_000);

  it('asks again with the same operation when Core does not answer the start', async () => {
    const core = fakeCore();
    const startRun = core.client.startRun;
    const operations: string[] = [];
    core.client.startRun = async (...args) => {
      operations.push(args[1].operationId);
      if (operations.length === 1) throw new Error('Core HTTP POST failed: The operation timed out.');
      return startRun(...args);
    };
    const { host, runtime } = await createRuntime(core.client);
    runtime.installInteractions({ approval: async () => ({ type: 'select-option', value: 'allow' }) });

    const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'next' })));

    expect(chunks).toContainEqual(expect.objectContaining({ type: 'text', content: 'decision:allow' }));
    expect(operations).toHaveLength(2);
    expect(operations[1]).toBe(operations[0]);
    await runtime.cleanup();
    await host.dispose();
  }, 15_000);

  describe('a Core that stops answering while a turn runs', () => {
    /** A run whose first `count` polls fail with `error`, and which then turns out complete. */
    const failingPolls = (error: () => Error, count: number) => {
      const core = quickCore();
      const getRun = core.client.getRun;
      let polls = 0;
      core.client.getRun = (async (...args: Parameters<typeof getRun>) => {
        if (++polls <= count) throw error();
        return getRun(...args);
      });
      return { ...core, polls: () => polls };
    };
    const unknownEnd = expect.objectContaining({
      type: 'notice', content: 'Grimoire could not establish whether this run completed.',
    });

    it('keeps watching a run for as long as Core is only too busy to answer', async () => {
      const core = failingPolls(() => new CoreTimeoutError('The operation timed out.'), 30);
      const { host, runtime } = await createRuntime(core.client);

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'next' })));

      expect(chunks).toContainEqual(expect.objectContaining({ type: 'text', content: 'hello' }));
      expect(chunks).not.toContainEqual(unknownEnd);
      await runtime.cleanup();
      await host.dispose();
    }, 20_000);

    it('gives up on a Core that is gone', async () => {
      const core = failingPolls(() => new Error('connect ECONNREFUSED'), Infinity);
      const { host, runtime } = await createRuntime(core.client);

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'next' })));

      expect(core.polls()).toBe(25);
      expect(chunks).toContainEqual(unknownEnd);
      await runtime.cleanup();
      await host.dispose();
    }, 20_000);

    it.each([
      ['fails', () => new CoreHttpError('broken', 500)],
      ['times out', () => new CoreTimeoutError('The operation timed out.')],
    ])('gives up when the run is answered for but reading its questions always %s', async (_how, error) => {
      const core = fakeCore();
      const listInboxQuestions = jest.fn(async () => { throw error(); });
      core.client.listInboxQuestions = listInboxQuestions;
      const { host, runtime } = await createRuntime(core.client);

      const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'next' })));

      expect(listInboxQuestions).toHaveBeenCalledTimes(25);
      expect(chunks).toContainEqual(unknownEnd);
      await runtime.cleanup();
      await host.dispose();
    }, 20_000);

    it('gives up on a busy Core once the person has asked for a stop', async () => {
      const core = failingPolls(() => new CoreTimeoutError('The operation timed out.'), Infinity);
      core.client.cancelRun = async () => { throw new CoreTimeoutError('The operation timed out.'); };
      const { host, runtime } = await createRuntime(core.client);

      const turn = collect(runtime.query(runtime.prepareTurn({ text: 'next' })));
      await until(() => core.polls() > 0);
      runtime.cancel();
      await turn;

      expect(core.polls()).toBeLessThanOrEqual(30);
      await runtime.cleanup();
      await host.dispose();
    }, 20_000);
  });

  it('leaves the end of the turn unknown when Core never answers the start', async () => {
    const core = fakeCore();
    const startRun = jest.fn(async () => { throw new Error('The operation timed out.'); });
    core.client.startRun = startRun;
    const { host, runtime } = await createRuntime(core.client);

    const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'next' })));

    expect(startRun).toHaveBeenCalledTimes(3);
    expect(chunks).toContainEqual(expect.objectContaining({
      type: 'notice', content: expect.stringContaining('may or may not have started'),
    }));
    // The wording of an indeterminate run; a failed one would be an error chunk.
    expect(chunks).toContainEqual(expect.objectContaining({
      type: 'notice', content: 'Grimoire could not establish whether this run completed.',
    }));
    expect(chunks).not.toContainEqual(expect.objectContaining({ type: 'error' }));
    await runtime.cleanup();
    await host.dispose();
  }, 15_000);

  it('does not claim nothing ran when a refusal follows an unanswered start', async () => {
    const core = fakeCore();
    let calls = 0;
    core.client.startRun = async () => {
      if (++calls === 1) throw new Error('The operation timed out.');
      throw new CoreHttpError('changed', 409, { code: 'session_settings_changed' });
    };
    const { host, runtime } = await createRuntime(core.client);

    const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'next' })));

    expect(chunks).toContainEqual(expect.objectContaining({
      type: 'notice', content: 'Grimoire could not establish whether this run completed.',
    }));
    await runtime.cleanup();
    await host.dispose();
  }, 15_000);

  it('takes an unanswered start back instead of sending it again when stopped', async () => {
    const core = fakeCore();
    let stop = () => {};
    const startRun = jest.fn(async (..._args: Parameters<CoreBackendClient['startRun']>): Promise<never> => {
      // A start times out long after the chat has taken hold of its run.
      await new Promise(resolve => setTimeout(resolve, 100));
      stop();
      throw new Error('The operation timed out.');
    });
    const withdrawRun = jest.fn(async () => ({ runId: null }));
    core.client.startRun = startRun;
    core.client.withdrawRun = withdrawRun;
    const { host, runtime } = await createRuntime(core.client);
    stop = () => runtime.cancel();

    await collect(runtime.query(runtime.prepareTurn({ text: 'next' })));
    await until(() => withdrawRun.mock.calls.length > 0);

    expect(startRun).toHaveBeenCalledTimes(1);
    expect(withdrawRun).toHaveBeenCalledWith(startRun.mock.calls[0][0], startRun.mock.calls[0][1].operationId, true);
    await runtime.cleanup();
    await host.dispose();
  }, 15_000);

  it('neither resends nor withdraws an unanswered start when the plugin unloads', async () => {
    const core = fakeCore();
    let unloading = false;
    let stop = () => {};
    const startRun = jest.fn(async (): Promise<never> => {
      unloading = true;
      stop();
      throw new Error('The operation timed out.');
    });
    const withdrawRun = jest.fn(async () => ({ runId: null }));
    core.client.startRun = startRun;
    core.client.withdrawRun = withdrawRun;
    const { host, runtime } = await createRuntime(core.client, 'normal', { isUnloadingPlugin: () => unloading });
    stop = () => runtime.cancel();

    void collect(runtime.query(runtime.prepareTurn({ text: 'next' })));
    await until(() => startRun.mock.calls.length > 0);
    // Past the pause before a start is asked again.
    await new Promise(resolve => setTimeout(resolve, 1500));

    expect(startRun).toHaveBeenCalledTimes(1);
    expect(withdrawRun).not.toHaveBeenCalled();
    await host.dispose();
  }, 15_000);

  it('withdraws the start when stopped while a resend is being refused', async () => {
    const core = fakeCore();
    let stop = () => {};
    let calls = 0;
    core.client.startRun = async () => {
      if (++calls === 1) throw new Error('The operation timed out.');
      stop();
      await new Promise(resolve => setTimeout(resolve, 100));
      throw new CoreHttpError('changed', 409, { code: 'session_settings_changed' });
    };
    const withdrawRun = jest.fn(async () => ({ runId: 'core-run-1' }));
    core.client.withdrawRun = withdrawRun;
    const { host, runtime } = await createRuntime(core.client);
    stop = () => runtime.cancel();

    await collect(runtime.query(runtime.prepareTurn({ text: 'next' })));
    await until(() => withdrawRun.mock.calls.length > 0);

    expect(calls).toBe(2);
    await runtime.cleanup();
    await host.dispose();
  }, 15_000);

  it('leaves the end unknown when a stopped start cannot be withdrawn', async () => {
    const core = fakeCore();
    let stop = () => {};
    core.client.startRun = async () => {
      await new Promise(resolve => setTimeout(resolve, 100));
      stop();
      throw new Error('The operation timed out.');
    };
    core.client.withdrawRun = async () => { throw new Error('Core is gone.'); };
    const { host, runtime } = await createRuntime(core.client);
    stop = () => runtime.cancel();

    const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'next' })));

    expect(chunks).toContainEqual(expect.objectContaining({
      type: 'notice', content: 'Grimoire could not establish whether this run completed.',
    }));
    await runtime.cleanup();
    await host.dispose();
  }, 15_000);

  it('shows the answer of a run that had ended before it could be withdrawn', async () => {
    const core = quickCore();
    let stop = () => {};
    core.client.startRun = async () => {
      await new Promise(resolve => setTimeout(resolve, 100));
      stop();
      throw new Error('The operation timed out.');
    };
    core.client.withdrawRun = jest.fn(async () => ({ runId: 'core-run-1', ended: true }));
    const cancelRun = jest.fn(core.client.cancelRun);
    core.client.cancelRun = cancelRun;
    const { host, runtime } = await createRuntime(core.client);
    stop = () => runtime.cancel();

    const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'next' })));

    expect(chunks).toContainEqual(expect.objectContaining({ type: 'text', content: 'hello' }));
    expect(cancelRun).not.toHaveBeenCalled();
    await runtime.cleanup();
    await host.dispose();
  }, 15_000);

  it.each([
    ['the start is being prepared', 'createThread' as const, 0],
    ['the start is being answered', 'startRun' as const, 1],
  ])('neither follows nor records a run when the plugin unloads while %s', async (_when, during, sent) => {
    const core = fakeCore();
    let unloading = false;
    let stop = () => {};
    const unload = async () => {
      await new Promise(resolve => setTimeout(resolve, 100));
      unloading = true;
      stop();
    };
    const saveLocalStorage = jest.fn();
    const startRun = jest.fn(core.client.startRun);
    core.client.startRun = startRun;
    const getRun = jest.fn(core.client.getRun);
    core.client.getRun = getRun;
    if (during === 'createThread') {
      core.client.createThread = async () => { await unload(); return { id: 'thread' }; };
    } else {
      startRun.mockImplementation(async (threadId: string) => {
        await unload();
        return { thread: { id: threadId }, run: { id: 'core-run-1', threadId } };
      });
    }
    const { host, runtime } = await createRuntime(core.client, 'normal', {
      app: { loadLocalStorage: () => null, saveLocalStorage },
      isUnloadingPlugin: () => unloading,
    });
    stop = () => runtime.cancel();

    void collect(runtime.query(runtime.prepareTurn({ text: 'next' })));
    await new Promise(resolve => setTimeout(resolve, 500));

    expect(startRun).toHaveBeenCalledTimes(sent);
    expect(getRun).not.toHaveBeenCalled();
    expect(saveLocalStorage).not.toHaveBeenCalled();
    await host.dispose();
  }, 15_000);

  it('neither follows nor records an ended run when the plugin unloads while it is withdrawn', async () => {
    const core = fakeCore();
    let unloading = false;
    let stop = () => {};
    core.client.startRun = async () => {
      await new Promise(resolve => setTimeout(resolve, 100));
      stop();
      throw new Error('The operation timed out.');
    };
    const withdrawRun = jest.fn(async () => {
      await new Promise(resolve => setTimeout(resolve, 100));
      unloading = true;
      return { runId: 'core-run-1', ended: true };
    });
    core.client.withdrawRun = withdrawRun;
    const getRun = jest.fn(core.client.getRun);
    core.client.getRun = getRun;
    const saveLocalStorage = jest.fn();
    const { host, runtime } = await createRuntime(core.client, 'normal', {
      app: { loadLocalStorage: () => null, saveLocalStorage },
      isUnloadingPlugin: () => unloading,
    });
    stop = () => runtime.cancel();

    void collect(runtime.query(runtime.prepareTurn({ text: 'next' })));
    await until(() => withdrawRun.mock.calls.length > 0);
    await new Promise(resolve => setTimeout(resolve, 500));

    expect(getRun).not.toHaveBeenCalled();
    expect(saveLocalStorage).not.toHaveBeenCalled();
    await host.dispose();
  }, 15_000);

  it('says why when running tasks keep a turn from being sent', async () => {
    const core = fakeCore();
    core.client.startRun = async () => {
      throw new CoreHttpError('changed', 409, { code: 'session_settings_changed' });
    };
    const { host, runtime } = await createRuntime(core.client);

    const chunks = await collect(runtime.query(runtime.prepareTurn({ text: 'next' })));

    expect(chunks).toContainEqual(expect.objectContaining({
      type: 'error', content: expect.stringContaining('background task'),
    }));
    await runtime.cleanup();
    await host.dispose();
  });
});

describe('reloading the plugin while Core works', () => {
  it('leaves the run going and collects its answer in the next instance', async () => {
    const storage = new Map<string, unknown>();
    const app = {
      loadLocalStorage: (key: string) => storage.get(key) ?? null,
      saveLocalStorage: (key: string, value: unknown) => { storage.set(key, value); },
    };
    let unloading = false;
    const core = fakeCore();
    const cancelRun = jest.fn(core.client.cancelRun);
    core.client.cancelRun = cancelRun;
    core.client.listInboxQuestions = async () => [];
    let status = 'running';
    core.client.getRun = async () => ({
      status, run: { id: 'core-run-1', outputText: status === 'completed' ? 'Finished later.' : '' },
    }) as never;

    const first = await createRuntime(core.client, 'normal', { app, isUnloadingPlugin: () => unloading });
    void collect(first.runtime.query(first.runtime.prepareTurn({ text: 'long work' })));
    await until(() => storage.size === 1);
    unloading = true;
    first.runtime.cancel();
    await first.host.dispose();
    expect(cancelRun).not.toHaveBeenCalled();

    const next = await createRuntime(core.client, 'normal', { app });
    const saved: CoreWokenAnswer[] = [];
    // The test tab has no conversation; record the run as a conversation would.
    storage.set('grimoire-core-pending-runs', [{ threadId: 'chat-conversation-conv-1', runId: 'core-run-1' }]);
    const working: Array<CoreWorkingRun | null> = [];
    const stop = next.chat.follow('conv-1', {
      saveAnswer: async answer => { saved.push(answer); return true; },
      showTasks: () => {},
      showWorking: run => { working.push(run); },
      callbacks: () => ({}),
    });
    // Said to be working while it is, or the chat looks as if it had ended there.
    await until(() => Boolean(working.at(-1)));
    await working.at(-1)?.stop();
    // The person's Stop, which is what cancels a task's run.
    expect(cancelRun).toHaveBeenCalledWith('core-run-1', true);
    status = 'completed';
    await until(() => saved.length === 1);
    await until(() => working.at(-1) === null);
    expect(saved[0]).toMatchObject({ messageId: 'assistant-core-core-run-1', text: 'Finished later.' });
    await until(() => storage.get('grimoire-core-pending-runs') === null);
    stop();
    await next.host.dispose();
  });

  it('shows a turn still watched from a closed chat as running, and stops it', async () => {
    const storage = new Map<string, unknown>();
    const app = {
      loadLocalStorage: (key: string) => storage.get(key) ?? null,
      saveLocalStorage: (key: string, value: unknown) => { storage.set(key, value); },
    };
    const core = fakeCore();
    const cancelRun = jest.fn(core.client.cancelRun);
    core.client.cancelRun = cancelRun;
    core.client.listInboxQuestions = async () => [];
    core.client.getRun = async () => ({ status: 'running', run: { id: 'core-run-1', outputText: '' } }) as never;
    const open = await createRuntime(core.client, 'normal', { app });
    void collect(open.runtime.query(open.runtime.prepareTurn({ text: 'long work' })));
    await until(() => storage.size === 1);
    storage.set('grimoire-core-pending-runs', [{ threadId: 'chat-conversation-conv-1', runId: 'core-run-1' }]);
    const working: Array<CoreWorkingRun | null> = [];
    const stop = open.chat.follow('conv-1', {
      saveAnswer: async () => true,
      showTasks: () => {},
      showWorking: run => { working.push(run); },
      callbacks: () => ({}),
    });

    await until(() => Boolean(working.at(-1)));
    expect(working.at(-1)?.watched).toBe(true);
    await working.at(-1)?.stop();
    expect(cancelRun).toHaveBeenCalledWith('core-run-1', true);
    stop();
    await open.host.dispose();
  });

  it('shows a task that waits for a person and cancels it on request', async () => {
    const core = fakeCore();
    core.client.getThreadBackground = async () => ({
      sessions: [], runs: [], waiting: { taskId: 'task-1', inboxDownSinceMs: null },
    });
    core.client.listInboxQuestions = async () => [];
    const cancelTask = jest.fn(async () => {});
    core.client.cancelTask = cancelTask;
    const { host, chat } = await createRuntime(core.client);
    const working: Array<CoreWorkingRun | null> = [];
    const stop = chat.follow('conv-1', {
      saveAnswer: async () => true,
      showTasks: () => {},
      showWorking: run => { working.push(run); },
      callbacks: () => ({}),
    });

    await until(() => Boolean(working.at(-1)));
    expect(working.at(-1)?.waiting).toEqual({ inboxDown: false });
    await working.at(-1)?.stop();
    expect(cancelTask).toHaveBeenCalledWith('task-1');
    stop();
    await host.dispose();
  });
});

async function until(done: () => boolean): Promise<void> {
  for (let i = 0; i < 400 && !done(); i += 1) {
    await new Promise(resolve => setTimeout(resolve, 10));
  }
  expect(done()).toBe(true);
}

describe('Grimoire tools for a Core run', () => {
  const origin = { conversationId: 'conv-1', providerId: 'claude', threadTitle: 'A thread' };
  const open = (id: string, conversationId: string) => ({
    item: { id, status: 'open', question: `q-${id}`, origin: { conversationId } },
  });

  async function send(backend: 'local' | 'wordstation', servesTools: boolean) {
    const core = fakeCore();
    const describe = jest.fn(async () => ({ key: 'k', servesTools }));
    core.client.describeGrimoireTools = describe;
    core.client.listInboxQuestions = async () => [];
    core.client.getRun = async () => ({ status: 'completed', run: { id: 'core-run-1', outputText: 'ok' } }) as never;
    const { host, runtime } = await createRuntime(core.client, 'normal', {
      settings: { permissionMode: 'normal', inboxBackend: backend },
      app: { vault: { getName: () => 'notebooks' }, loadLocalStorage: () => 'pc-1' },
      inbox: { isReady: () => true, entries: () => [open('itm_1', 'conv-1'), open('itm_2', 'other')] },
      grimoireMcpServer: {
        start: async () => {},
        registerSession: () => {},
        getMcpServerConfig: () => ({ name: 'grimoire', command: 'node', args: ['relay.cjs', 'http://127.0.0.1:5/mcp'] }),
      },
    });
    runtime.installInteractions({
      humanAsker: () => ({}) as never,
      inboxOrigin: () => origin,
    });
    runtime.syncConversationState({ id: 'conv-1', sessionId: null, providerState: {} });
    await collect(runtime.query(runtime.prepareTurn({ text: 'ask me' })));
    await runtime.cleanup();
    await host.dispose();
    return { describe, input: core.started[0][1] };
  }

  it('leaves the tools of a wordstation thread to Core', async () => {
    const { describe, input } = await send('wordstation', true);

    expect(describe).toHaveBeenCalledWith('chat-conversation-conv-1', {
      vaultName: 'notebooks',
      vaultId: 'pc-1',
      pluginServerUrl: 'http://127.0.0.1:5/mcp',
      tools: ['ask_human', 'withdraw_human_request'],
      origin,
      openItems: [{ id: 'itm_1', question: 'q-itm_1' }],
      openInVault: 2,
    });
    expect(input.mcpServers).toEqual([]);
    expect(input.prompt).toContain('ask_human, withdraw_human_request.');
    expect(input.prompt).not.toContain('clarify_human_request');
  });

  it('offers remote managed MCP servers to Core next to the stdio ones', async () => {
    const core = fakeCore();
    core.client.listInboxQuestions = async () => [];
    core.client.getRun = async () => ({ status: 'completed', run: { id: 'core-run-1', outputText: 'ok' } }) as never;
    const managed = {
      local: { command: 'node', args: ['s.js'], env: { K: 'v' } },
      docs: { type: 'http', url: 'http://127.0.0.1:9/mcp', headers: { Authorization: 'Bearer t' } },
      feed: { type: 'sse', url: 'https://example.test/sse' },
      bare: { url: 'https://example.test/bare' },
    };
    const { host, runtime } = await createRuntime(core.client, 'normal', {
      getApplicationRuntimeOrNull: () => ({
        workspaceServicesFor: () => ({ mcpManager: { getActiveServers: () => managed } }),
      }),
    });
    runtime.syncConversationState({ id: 'conv-1', sessionId: null, providerState: {} });
    await collect(runtime.query(runtime.prepareTurn({ text: 'hi' })));
    await runtime.cleanup();
    await host.dispose();

    expect(core.started[0][1].mcpServers).toEqual([
      { name: 'local', command: 'node', args: ['s.js'], env: { K: 'v' } },
      { name: 'docs', type: 'http', url: 'http://127.0.0.1:9/mcp', headers: { Authorization: 'Bearer t' } },
      { name: 'feed', type: 'sse', url: 'https://example.test/sse' },
      { name: 'bare', type: 'http', url: 'https://example.test/bare' },
    ]);
  });

  it('keeps its own server when Core cannot serve them', async () => {
    const { input } = await send('wordstation', false);

    expect(input.mcpServers).toEqual([expect.objectContaining({ name: 'grimoire', args: ['relay.cjs', 'http://127.0.0.1:5/mcp'] })]);
    expect(input.prompt).toContain('clarify_human_request');
  });

  it('takes the tools back from Core when the inbox is the vault’s own', async () => {
    const { describe, input } = await send('local', true);

    expect(describe).toHaveBeenCalledWith('chat-conversation-conv-1', expect.objectContaining({ tools: [] }));
    expect(input.mcpServers).toEqual([expect.objectContaining({ name: 'grimoire' })]);
  });
});

describe('a run Core began', () => {
  it('is drawn as it goes, without starting a run or describing the thread', async () => {
    const core = quickCore(undefined, undefined, 'done by Core');
    const describe = jest.fn(async () => ({ key: 'k', servesTools: false }));
    core.client.describeGrimoireTools = describe;
    const { host, runtime } = await createRuntime(core.client);

    const chunks = await collect(runtime.query(
      runtime.prepareTurn({ text: 'Build it', observedRunId: 'core-run-1' }),
    ));

    expect(chunks).toContainEqual({ type: 'text', content: 'done by Core' });
    expect(core.started).toEqual([]);
    expect(describe).not.toHaveBeenCalled();
    await runtime.cleanup();
    await host.dispose();
  });

  it('is offered to the chat once, and not saved as a second answer', async () => {
    const core = quickCore();
    core.client.getThreadBackground = async () => ({
      sessions: [],
      runs: [{ id: 'core-run-9', status: 'completed', output: 'x', createdAtMs: 1, source: 'a2a', display: 'Build it', ownsCompletion: true }],
    });
    const { host, chat, runtime } = await createRuntime(core.client);
    const observeRun = jest.fn().mockReturnValueOnce(false).mockReturnValue(true);
    const saveAnswer = jest.fn(async () => true);

    const stop = chat.follow('conv-1', {
      observeRun, saveAnswer, showTasks: () => {}, showWorking: () => {}, callbacks: () => ({}),
    });
    await new Promise(resolve => setTimeout(resolve, 80));
    stop();

    // Busy the first time, taken the second, and never asked again.
    expect(observeRun).toHaveBeenCalledTimes(2);
    expect(observeRun).toHaveBeenCalledWith({
      runId: 'core-run-9', display: 'Build it', ownsCompletion: true, createdAtMs: 1, running: false, output: 'x',
    });
    expect(saveAnswer).not.toHaveBeenCalled();
    await runtime.cleanup();
    await host.dispose();
  });
});

describe('publishing what a delegated task may run on', () => {
  it('gives each provider Core runs the permission mode the person set for that provider', async () => {
    const vaultPath = mkdtempSync(path.join(tmpdir(), 'grimoire-core-'));
    const published = jest.fn(async (_roleId: string, _choices: unknown) => undefined);
    const nothing = async () => undefined;
    const client = {
      ...quickCore().client,
      getA2aSettings: async () => ({ enabled: true, shadow: false, allowFullAccess: false }),
      reportPersonWrote: nothing,
      createProject: nothing,
      createRole: nothing,
      createAgent: nothing,
      updateAgent: nothing,
      publishRoleExecution: nothing,
      publishRoleChoices: published,
      publishRolePolicy: nothing,
      publishRoleInstructions: nothing,
      bindThreadAgent: nothing,
      getThreadManaged: async () => ({ managed: true }),
    } as never;
    const notes: Record<string, string> = {
      'roles/pm.md': '---\nspawn:\n  - role: roles/developer.md\n---\nYou manage.',
      'roles/developer.md': 'You build.',
    };
    const offered = (providerId: string) => ({
      providerId, models: [{ id: `${providerId}-model`, reasoning: ['high'], usual: true }],
    });
    const { host, runtime } = await createRuntime(client, 'normal', {
      app: {
        vault: {
          adapter: { basePath: vaultPath },
          configDir: '.obsidian',
          getFileByPath: (file: string) => (file in notes ? { path: file } : null),
          cachedRead: async (file: { path: string }) => notes[file.path],
        },
      },
      settings: {
        settingsProvider: 'claude',
        permissionMode: 'normal',
        savedProviderPermissionMode: { claude: 'normal', codex: 'full_access' },
        contextEngine: { projectWorkspaces: [] },
      },
      delegateModelChoices: () => [offered('claude'), offered('codex'), offered('opencode')],
      getApplicationRuntimeOrNull: () => ({ runsOnCore: () => true, workspaceServicesFor: () => null }),
    });
    runtime.syncConversationState({ id: 'conv-choices', sessionId: null, providerState: {} });

    await collect(runtime.query(runtime.prepareTurn({
      text: 'delegate it',
      threadRoleContext: { notePath: 'roles/pm.md', name: 'PM', instructions: 'You manage.' },
    } as never), [], {}));

    expect(published).toHaveBeenCalledTimes(1);
    // OpenCode is not run by Core, so it is not offered.
    expect(published.mock.calls[0][1]).toEqual([
      {
        provider: 'claude',
        execution: expect.objectContaining({ providerId: 'claude', permissionMode: 'approval_required' }),
        models: [{ id: 'claude-model', model: 'claude-model', reasoning: ['high'], usual: true }],
      },
      {
        provider: 'codex',
        execution: expect.objectContaining({ providerId: 'codex', permissionMode: 'full_access' }),
        models: [{ id: 'codex-model', model: 'codex-model', reasoning: ['high'], usual: true }],
      },
    ]);

    await runtime.cleanup();
    await host.dispose();
    rmSync(vaultPath, { recursive: true, force: true });
  });
});
