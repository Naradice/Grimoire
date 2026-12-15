import { CoreHttpClient } from '@/core/next/CoreHttpClient';

const TOKEN = 'a'.repeat(64);

describe('the services of a project, as the plugin asks Core for them', () => {
  function clientAnswering(body: unknown) {
    const calls: { url: string; method?: string; auth?: string }[] = [];
    const fetchImpl = jest.fn(async (url: string, init: RequestInit) => {
      calls.push({ url, method: init.method, auth: (init.headers as Record<string, string>).Authorization });
      return new Response(JSON.stringify(body), { status: 200 });
    });
    const client = new CoreHttpClient({
      baseUrl: 'http://127.0.0.1:49157', token: TOKEN, fetchImpl: fetchImpl as unknown as typeof fetch,
    });
    return { client, calls };
  }

  it('lists them behind Core\'s token, with the project in the path', async () => {
    const { client, calls } = clientAnswering({ services: [] });

    expect((await client.listServices('proj/1')).services).toEqual([]);
    expect(calls).toEqual([{
      url: 'http://127.0.0.1:49157/projects/proj%2F1/services', method: 'GET', auth: `Bearer ${TOKEN}`,
    }]);
  });

  it('stops one by name', async () => {
    const { client, calls } = clientAnswering({ status: 'stopped' });

    expect((await client.stopService('p', 'web server')).status).toBe('stopped');
    expect(calls[0]).toMatchObject({ url: 'http://127.0.0.1:49157/projects/p/services/web%20server/stop', method: 'POST' });
  });

  it('refuses an empty project or name', async () => {
    const { client } = clientAnswering({});

    await expect(client.listServices(' ')).rejects.toThrow();
    await expect(client.stopService('p', '')).rejects.toThrow();
  });
});
