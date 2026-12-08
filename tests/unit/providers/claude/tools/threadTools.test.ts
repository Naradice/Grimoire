import type { ThreadCloser } from '@/core/threads/threadClose';
import type { ThreadSpawner } from '@/core/threads/threadSpawn';
import { createGrimoireToolServer, grimoireAllowedTools } from '@/providers/claude/tools/grimoireTools';
import { CLOSE_THREAD_TOOL, START_THREAD_TOOL } from '@/providers/claude/tools/threadTools';

function createThreadToolServer(spawn: ThreadSpawner) {
  return createGrimoireToolServer({ threadSpawner: spawn });
}

interface FakeServer {
  name: string;
  tools: { name: string; handler: (args: Record<string, unknown>) => Promise<{ content: { text: string }[]; isError?: boolean }> }[];
}

describe('the start_thread tool', () => {
  it('is named so the model sees mcp__grimoire__start_thread', () => {
    expect(START_THREAD_TOOL).toBe('mcp__grimoire__start_thread');
  });

  it('starts a thread and reports where it went', async () => {
    const spawn = jest.fn(async () => ({ ok: true as const, threadId: 'conv-9', title: 'Dev' }));
    const server = createThreadToolServer(spawn) as unknown as FakeServer;

    const result = await server.tools[0].handler({ role: 'R.md', message: 'Do it', title: 'Dev' });

    expect(spawn).toHaveBeenCalledWith({ role: 'R.md', message: 'Do it', title: 'Dev' });
    expect(result.isError).toBeUndefined();
    expect(result.content[0].text).toContain('conv-9');
  });

  it('passes the project folder on', async () => {
    const spawn = jest.fn(async () => ({ ok: true as const, threadId: 'c', title: 'PM' }));
    const server = createThreadToolServer(spawn) as unknown as FakeServer;

    await server.tools[0].handler({ role: 'R.md', message: 'Go', folder: 'Development/finance' });

    expect(spawn).toHaveBeenCalledWith({ role: 'R.md', message: 'Go', folder: 'Development/finance' });
  });

  it('hands a refusal back as an error the model can act on', async () => {
    const server = createThreadToolServer(async () => ({
      ok: false as const, reason: 'limit' as const, message: 'Two are already working.',
    })) as unknown as FakeServer;

    const result = await server.tools[0].handler({ role: 'R.md', message: 'Do it' });

    expect(result).toMatchObject({ isError: true, content: [{ text: 'Two are already working.' }] });
  });
});

describe('the close_thread tool', () => {
  function closeServer(close: ThreadCloser) {
    const server = createGrimoireToolServer({ threadSpawner: jest.fn(), threadCloser: close }) as unknown as FakeServer;
    return server.tools.find(candidate => candidate.name === 'close_thread')!;
  }

  it('is named so the model sees mcp__grimoire__close_thread, and allowed beside start_thread', () => {
    expect(CLOSE_THREAD_TOOL).toBe('mcp__grimoire__close_thread');
    expect(grimoireAllowedTools({ threadSpawner: jest.fn(), threadCloser: jest.fn() }))
      .toEqual(expect.arrayContaining([START_THREAD_TOOL, CLOSE_THREAD_TOOL]));
    expect(grimoireAllowedTools({})).not.toContain(CLOSE_THREAD_TOOL);
  });

  it('closes the thread it names and says so', async () => {
    const close = jest.fn(async () => ({ ok: true as const, title: 'T-001', openInboxItems: 0 }));

    const result = await closeServer(close).handler({ thread: 'conv-9' });

    expect(close).toHaveBeenCalledWith({ thread: 'conv-9' });
    expect(result.isError).toBeUndefined();
    expect(result.content[0].text).toBe('Closed "T-001".');
  });

  it('mentions open inbox items, whose answers reopen the thread', async () => {
    const result = await closeServer(async () => ({ ok: true as const, title: 'T', openInboxItems: 2 }))
      .handler({ thread: 'T' });

    expect(result.content[0].text).toContain('2 open inbox item(s)');
  });

  it('hands a refusal back as an error', async () => {
    const result = await closeServer(async () => ({
      ok: false as const, reason: 'working' as const, message: '"T" is still working.',
    })).handler({ thread: 'T' });

    expect(result).toMatchObject({ isError: true, content: [{ text: '"T" is still working.' }] });
  });
});
