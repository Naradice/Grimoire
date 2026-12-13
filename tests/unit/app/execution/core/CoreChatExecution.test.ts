import '@/providers';

import { TestDurableStorage } from '@test/unit/core/persistence/TestDurableStorage';

import { CoreChatExecution } from '@/app/execution/core/CoreChatExecution';
import { ExecutionKernelHost } from '@/app/execution/ExecutionKernelHost';
import type { CoreBackendClient } from '@/core/next/CoreExecutionBackend';
import { CoreHttpError, type CoreInboxQuestion } from '@/core/next/CoreHttpClient';
import type { StreamChunk } from '@/core/types';
import { claudeProviderModule } from '@/providers/claude/ClaudeProviderModule';

/** A Core that asks for one approval, then finishes once it has been answered. */
function fakeCore() {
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
  });
  const client: CoreBackendClient = {
    createThread: async () => ({ id: 'thread' }),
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
  };
  return { client, started };
}

async function createRuntime(client: CoreBackendClient, permissionMode = 'normal') {
  const host = new ExecutionKernelHost({
    storage: new TestDurableStorage(),
    scheduler: { setTimeout: () => undefined, clearTimeout: () => undefined },
    reportShutdownFailure: () => {},
  });
  const chat = new CoreChatExecution({
    plugin: { settings: { permissionMode }, recordDebugLog: () => {} } as never,
    registry: host.registry,
    providerId: 'claude',
    descriptor: claudeProviderModule.execution.descriptor,
    capabilities: claudeProviderModule.capabilities,
    connection: async () => ({ baseUrl: 'http://127.0.0.1:1', token: 'token' }),
    client: () => client,
  });
  host.registerBackend(chat.createBackendRegistration());
  await host.start();
  return { host, runtime: chat.createRuntime() };
}

async function collect(chunks: AsyncIterable<StreamChunk>): Promise<StreamChunk[]> {
  const seen: StreamChunk[] = [];
  for await (const chunk of chunks) seen.push(chunk);
  return seen;
}

describe('chat over Grimoire Core', () => {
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

  it('asks Core to confirm nothing only when the chat is on auto-approve', async () => {
    const core = fakeCore();
    const { host, runtime } = await createRuntime(core.client, 'full_access');
    runtime.installInteractions({ approval: async () => ({ type: 'select-option', value: 'allow' }) });

    await collect(runtime.query(runtime.prepareTurn({ text: 'run it' })));

    expect(core.started[0][1]).toMatchObject({ permissionMode: 'full_access' });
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
