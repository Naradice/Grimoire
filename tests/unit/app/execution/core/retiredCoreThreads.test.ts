import { RETIRED_THREADS_PATH, RetiredCoreThreads } from '@/app/execution/core/retiredCoreThreads';

function setup() {
  const stored = new Map<string, string>();
  const files = {
    exists: async (path: string) => stored.has(path),
    read: async (path: string) => stored.get(path)!,
    write: async (path: string, content: string) => { stored.set(path, content); },
    delete: async (path: string) => { stored.delete(path); },
  };
  const told: string[] = [];
  const core = { away: false };
  const host = {
    files: () => files,
    tellCore: async (threadId: string) => {
      if (core.away) throw new Error('away');
      told.push(threadId);
    },
  };
  return { stored, told, core, host };
}

describe('RetiredCoreThreads', () => {
  it('tells Core at once and keeps nothing', async () => {
    const { stored, told, host } = setup();

    await new RetiredCoreThreads(host).retire('chat-a');

    expect(told).toEqual(['chat-a']);
    expect(stored.size).toBe(0);
  });

  it('keeps what Core has not taken, across a restart of the plugin', async () => {
    const { stored, told, core, host } = setup();
    core.away = true;
    const first = new RetiredCoreThreads(host);
    await first.retire('chat-a');
    await first.retire('chat-b');
    expect(JSON.parse(stored.get(RETIRED_THREADS_PATH)!)).toEqual(['chat-a', 'chat-b']);

    core.away = false;
    await new RetiredCoreThreads(host).flush();

    expect(told).toEqual(['chat-a', 'chat-b']);
    expect(stored.size).toBe(0);
  });
});
