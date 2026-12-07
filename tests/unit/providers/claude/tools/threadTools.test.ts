import type { ThreadSpawner } from '@/core/threads/threadSpawn';
import { createGrimoireToolServer } from '@/providers/claude/tools/grimoireTools';
import { START_THREAD_TOOL } from '@/providers/claude/tools/threadTools';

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
