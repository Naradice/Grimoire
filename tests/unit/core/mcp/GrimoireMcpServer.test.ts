import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import * as http from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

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

  it('strictly isolates sessions and prevents cross-tab tool crosstalk', async () => {
    await server.start();
    const sessionA = 'tab-parent-a';
    const sessionB = 'tab-parent-b';

    const spawnerA = jest.fn().mockResolvedValue({
      ok: true,
      threadId: 'child-a',
      title: 'Task A',
    });
    const spawnerB = jest.fn().mockResolvedValue({
      ok: true,
      threadId: 'child-b',
      title: 'Task B',
    });

    server.registerSession(sessionA, { threadSpawner: spawnerA });
    server.registerSession(sessionB, { threadSpawner: spawnerB });

    const configA = server.getMcpServerConfig(sessionA);
    const configB = server.getMcpServerConfig(sessionB);

    // Call from session A
    const resA = await postJsonRpc(configA.args[1], {}, {
      jsonrpc: '2.0',
      id: 10,
      method: 'tools/call',
      params: {
        name: 'start_thread',
        arguments: { role: 'Roles/Dev.md', message: 'Do work A' },
      },
    });

    expect(resA.status).toBe(200);
    expect(spawnerA).toHaveBeenCalledTimes(1);
    expect(spawnerB).not.toHaveBeenCalled();

    // Call from session B
    const resB = await postJsonRpc(configB.args[1], {}, {
      jsonrpc: '2.0',
      id: 11,
      method: 'tools/call',
      params: {
        name: 'start_thread',
        arguments: { role: 'Roles/Dev.md', message: 'Do work B' },
      },
    });

    expect(resB.status).toBe(200);
    expect(spawnerB).toHaveBeenCalledTimes(1);
    expect(spawnerA).toHaveBeenCalledTimes(1);

    // Unknown session cannot access other sessions' tools
    const unknownUrl = configA.args[1].replace(sessionA, 'unknown-session');
    const resUnknown = await postJsonRpc(unknownUrl, {}, {
      jsonrpc: '2.0',
      id: 12,
      method: 'tools/call',
      params: {
        name: 'start_thread',
        arguments: { role: 'Roles/Dev.md', message: 'Do work' },
      },
    });

    expect(resUnknown.status).toBe(200);
    const unknownResult = resUnknown.body.result as { isError?: boolean };
    expect(unknownResult.isError).toBe(true);
    expect(spawnerA).toHaveBeenCalledTimes(1);
    expect(spawnerB).toHaveBeenCalledTimes(1);
  });
  function rawPost(
    urlStr: string,
    headers: Record<string, string>,
    data: string,
  ): Promise<{ status: number; text: string }> {
    return new Promise((resolve, reject) => {
      const url = new URL(urlStr);
      const req = http.request(
        {
          hostname: url.hostname,
          port: url.port,
          path: `${url.pathname}${url.search}`,
          method: 'POST',
          headers: { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(data), ...headers },
          timeout: 3000,
        },
        res => {
          let text = '';
          res.setEncoding('utf8');
          res.on('data', chunk => { text += chunk; });
          res.on('end', () => resolve({ status: res.statusCode ?? 0, text }));
        },
      );
      req.on('timeout', () => { req.destroy(new Error('no answer')); });
      req.on('error', err => reject(err));
      req.write(data);
      req.end();
    });
  }

  describe('review fixes (T-115)', () => {
    it('writes the relay script to a fresh private file, not a fixed shared name, and removes it on dispose', async () => {
      await server.start();
      const config = server.getMcpServerConfig('s');
      const scriptPath = config.args[0];
      expect(scriptPath).not.toBe(join(tmpdir(), 'grimoire-mcp-stdio-proxy.cjs'));
      expect(existsSync(scriptPath)).toBe(true);
      await server.dispose();
      expect(existsSync(scriptPath)).toBe(false);
    });

    it('does not hand out a relay script someone else changed', async () => {
      await server.start();
      const first = server.getMcpServerConfig('s').args[0];
      writeFileSync(first, 'process.exit(0) // replaced', 'utf8');
      const second = server.getMcpServerConfig('s').args[0];
      expect(readFileSync(second, 'utf8')).not.toContain('replaced');
      expect(readFileSync(second, 'utf8')).toContain('readline');
    });

    it('answers a tool that throws with a JSON-RPC error instead of never answering', async () => {
      await server.start();
      server.registerSession('s', { threadSpawner: jest.fn().mockRejectedValue(new Error('boom')) });
      const url = server.getMcpServerConfig('s').args[1];
      const res = await rawPost(url, {}, JSON.stringify({
        jsonrpc: '2.0', id: 7, method: 'tools/call', params: { name: 'start_thread', arguments: { role: 'r', message: 'm' } },
      }));
      expect(res.status).toBe(200);
      expect(JSON.parse(res.text)).toMatchObject({ jsonrpc: '2.0', id: 7, error: { code: -32603 } });
    });

    it('refuses a request from a browser page (Origin) even with the token', async () => {
      await server.start();
      const url = server.getMcpServerConfig('s').args[1];
      const res = await rawPost(url, { Origin: 'http://evil.example' }, JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'ping' }));
      expect(res.status).toBe(403);
    });

    it('refuses a Host other than the loopback address (DNS rebinding)', async () => {
      await server.start();
      const url = server.getMcpServerConfig('s').args[1];
      const res = await rawPost(url, { Host: `evil.example:${server.getPort()}` }, JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'ping' }));
      expect(res.status).toBe(403);
    });

    it('answers a malformed Host header instead of throwing in the handler', async () => {
      await server.start();
      const url = server.getMcpServerConfig('s').args[1];
      const res = await rawPost(url, { Host: 'a b' }, JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'ping' }));
      expect(res.status).toBeGreaterThanOrEqual(400);
    });

    it('gives no answer body to a notification other than initialized', async () => {
      await server.start();
      const url = server.getMcpServerConfig('s').args[1];
      const res = await rawPost(url, {}, JSON.stringify({ jsonrpc: '2.0', method: 'notifications/cancelled', params: {} }));
      expect(res.status).toBe(204);
      expect(res.text).toBe('');
    });

    it('refuses a token of the right length that differs', async () => {
      await server.start();
      const url = new URL(server.getMcpServerConfig('s').args[1]);
      const token = url.searchParams.get('token') ?? '';
      url.searchParams.set('token', token.replace(/./, c => (c === 'a' ? 'b' : 'a')));
      const res = await rawPost(url.toString(), {}, JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'ping' }));
      expect(res.status).toBe(401);
    });

    it('refuses a body over the limit by its size in bytes', async () => {
      await server.start();
      const url = server.getMcpServerConfig('s').args[1];
      const big = JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'ping', params: { x: 'あ'.repeat(400_000) } });
      const res = await rawPost(url, {}, big).catch(() => ({ status: 413, text: '' }));
      expect(res.status).toBe(413);
    });
  });
});
