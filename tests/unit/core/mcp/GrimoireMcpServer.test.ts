import * as http from 'node:http';

import { GrimoireMcpServer } from '@/core/mcp/GrimoireMcpServer';

describe('GrimoireMcpServer', () => {
  let server: GrimoireMcpServer;

  beforeEach(() => {
    server = new GrimoireMcpServer();
  });

  afterEach(async () => {
    await server.dispose();
  });

  function postJsonRpc(
    urlStr: string,
    headers: Record<string, string>,
    body: Record<string, unknown>,
  ): Promise<{ status: number; body: Record<string, unknown> }> {
    return new Promise((resolve, reject) => {
      const url = new URL(urlStr);
      const data = JSON.stringify(body);
      const req = http.request(
        {
          hostname: url.hostname,
          port: url.port,
          path: `${url.pathname}${url.search}`,
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            'Content-Length': Buffer.byteLength(data),
            ...headers,
          },
        },
        res => {
          let responseData = '';
          res.setEncoding('utf8');
          res.on('data', chunk => { responseData += chunk; });
          res.on('end', () => {
            try {
              const parsed = responseData ? JSON.parse(responseData) : {};
              resolve({ status: res.statusCode ?? 0, body: parsed });
            } catch (err) {
              reject(err instanceof Error ? err : new Error(String(err)));
            }
          });
        },
      );
      req.on('error', err => reject(err instanceof Error ? err : new Error(String(err))));
      req.write(data);
      req.end();
    });
  }

  it('starts and stops cleanly', async () => {
    expect(server.isRunning).toBe(false);
    await server.start();
    expect(server.isRunning).toBe(true);
    expect(server.getPort()).toBeGreaterThan(0);

    await server.dispose();
    expect(server.isRunning).toBe(false);
    expect(server.getPort()).toBe(0);
  });

  it('refuses unauthorized requests', async () => {
    await server.start();
    const config = server.getMcpServerConfig('test-session');
    expect(config.type).toBe('stdio');
    expect(config.name).toBe('grimoire');

    // Without authorization header and without token in url
    const url = new URL(config.args[1]);
    url.searchParams.delete('token');

    const res = await postJsonRpc(url.toString(), {}, {
      jsonrpc: '2.0',
      id: 1,
      method: 'initialize',
    });

    expect(res.status).toBe(401);
  });

  it('answers initialize with server capabilities and info', async () => {
    await server.start();
    const config = server.getMcpServerConfig('test-session');
    const urlStr = config.args[1];

    const res = await postJsonRpc(urlStr, {}, {
      jsonrpc: '2.0',
      id: 1,
      method: 'initialize',
      params: { protocolVersion: '2024-11-05' },
    });

    expect(res.status).toBe(200);
    expect(res.body).toEqual({
      jsonrpc: '2.0',
      id: 1,
      result: {
        protocolVersion: '2024-11-05',
        capabilities: { tools: {} },
        serverInfo: {
          name: 'grimoire',
          version: expect.any(String),
        },
      },
    });
  });

  it('lists tools according to registered session capabilities', async () => {
    await server.start();
    const sessionId = 'session-with-spawner';
    const unregister = server.registerSession(sessionId, {
      threadSpawner: jest.fn(),
    });

    const config = server.getMcpServerConfig(sessionId);
    const urlStr = config.args[1];

    const res = await postJsonRpc(urlStr, {}, {
      jsonrpc: '2.0',
      id: 2,
      method: 'tools/list',
    });

    expect(res.status).toBe(200);
    const tools = (res.body.result as { tools: Array<{ name: string }> }).tools;
    expect(tools.map(t => t.name)).toEqual(['start_thread']);

    // Another session with empty capabilities should return empty tools
    const emptyConfig = server.getMcpServerConfig('session-empty');
    const emptyUnregister = server.registerSession('session-empty', {});
    const resEmpty = await postJsonRpc(emptyConfig.args[1], {}, {
      jsonrpc: '2.0',
      id: 3,
      method: 'tools/list',
    });
    expect((resEmpty.body.result as { tools: unknown[] }).tools).toEqual([]);
    emptyUnregister();
    unregister();
  });

  it('executes tools/call through registered handlers', async () => {
    await server.start();
    const sessionId = 'session-with-asker';
    const asker = {
      ask: jest.fn().mockResolvedValue({
        ok: true,
        id: 'inbox-item-99',
        title: 'Question',
        duplicate: false,
        options: [],
      }),
      withdraw: jest.fn(),
      clarify: jest.fn(),
    };
    server.registerSession(sessionId, { humanAsker: asker });

    const config = server.getMcpServerConfig(sessionId);
    const urlStr = config.args[1];

    const res = await postJsonRpc(urlStr, {}, {
      jsonrpc: '2.0',
      id: 4,
      method: 'tools/call',
      params: {
        name: 'ask_human',
        arguments: {
          kind: 'decision',
          question: 'Need your decision',
        },
      },
    });

    expect(res.status).toBe(200);
    const result = res.body.result as { content: Array<{ type: string; text: string }> };
    expect(result.content[0]?.text).toContain('Registered inbox item inbox-item-99');
  });
});
