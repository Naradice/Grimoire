import * as http from 'node:http';
import type { AddressInfo } from 'node:net';

import { handleToolMessage } from '@/coreTools/toolServer';

const KEY = 'k'.repeat(64);
const TODAY = new Date('2026-12-14T09:00:00Z');

interface Seen { readonly route: string; readonly auth?: string; readonly body: any }

describe('the grimoire tool script of a Core run', () => {
  let server: http.Server;
  let baseUrl: string;
  let seen: Seen[];
  let context: Record<string, unknown>;
  let answers: Record<string, unknown>;

  beforeEach(async () => {
    seen = [];
    context = {
      vaultName: 'notebooks',
      tools: ['ask_human', 'withdraw_human_request', 'clarify_human_request', 'start_thread'],
      origin: { conversationId: 'conv-a', providerId: 'claude', threadTitle: 'A thread' },
      openItems: [],
      openInVault: 0,
      added: [],
    };
    answers = {
      'POST /tools/inbox/items': { status: 'registered', id: 'itm_1', deduplicated: false },
      'POST /tools/inbox/items/itm_1/withdraw': { status: 'withdrawn' },
    };
    server = http.createServer((request, response) => {
      let body = '';
      request.on('data', chunk => { body += String(chunk); });
      request.on('end', () => {
        const route = `${request.method} ${request.url}`;
        seen.push({ route, auth: request.headers.authorization, body: body ? JSON.parse(body) : null });
        const answer = route === 'GET /tools/inbox/context' ? context : answers[route];
        response.statusCode = answer ? 200 : 404;
        response.end(answer ? JSON.stringify(answer) : '');
      });
    });
    await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
    baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  });

  afterEach(async () => {
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  });

  async function rpc(method: string, params?: unknown, url = baseUrl): Promise<any> {
    const line = JSON.stringify({ jsonrpc: '2.0', id: 1, method, params });
    const answer = await handleToolMessage(line, { coreUrl: () => url, key: KEY, now: () => TODAY });
    return answer === undefined ? undefined : JSON.parse(answer).result;
  }

  const ask = (args: Record<string, unknown>, url?: string) =>
    rpc('tools/call', { name: 'ask_human', arguments: args }, url);

  const posted = () => seen.filter(entry => entry.route === 'POST /tools/inbox/items');

  it('offers the thread its tools, without the one wordstation cannot do', async () => {
    const { tools } = await rpc('tools/list');

    expect(tools.map((tool: { name: string }) => tool.name))
      .toEqual([
        'start_thread', 'ask_human', 'withdraw_human_request',
        'start_service', 'stop_service', 'service_status', 'service_logs',
      ]);
  });

  it('relays a service call to Core with the thread key, whatever the plugin offers', async () => {
    answers['POST /tools/services/start'] = { status: 'running', id: 'abc', pid: 7, state: 'running' };
    answers['POST /tools/services/stop'] = { status: 'refused', message: 'no project' };
    const args = { name: 'web', executable: 'node', cwd: 'C:\\app', ports: [8765] };

    const started = await rpc('tools/call', { name: 'start_service', arguments: args });
    const stopped = await rpc('tools/call', { name: 'stop_service', arguments: { name: 'web' } });

    expect(JSON.parse(started.content[0].text)).toMatchObject({ status: 'running', pid: 7 });
    expect(started.isError).toBeUndefined();
    expect(stopped.isError).toBe(true);
    const calls = seen.filter(entry => entry.route.startsWith('POST /tools/services/'));
    expect(calls.map(entry => [entry.route, entry.auth, entry.body.name]))
      .toEqual([['POST /tools/services/start', `Bearer ${KEY}`, 'web'], ['POST /tools/services/stop', `Bearer ${KEY}`, 'web']]);
  });

  it('offers the task tools only to a thread Core gave them to, and relays them with the key', async () => {
    context = { ...context, tools: ['report_task'] };
    answers['POST /tools/tasks/report'] = { task: { id: 'task-1' } };

    const { tools } = await rpc('tools/list');
    const names = tools.map((tool: { name: string }) => tool.name);
    const result = await rpc('tools/call', {
      name: 'report_task', arguments: { taskId: 'task-1', state: 'TASK_STATE_COMPLETED' },
    });
    const withheld = await rpc('tools/call', { name: 'delegate_task', arguments: {} });

    expect(names).toContain('report_task');
    expect(names).not.toContain('delegate_task');
    expect(result.isError).toBeUndefined();
    expect(withheld.isError).toBe(true);
    const call = seen.find(entry => entry.route === 'POST /tools/tasks/report');
    expect(call?.auth).toBe(`Bearer ${KEY}`);
    expect(call?.body).toMatchObject({ taskId: 'task-1', operationId: expect.any(String) });
  });

  it('says that a question blocks the task, only on a thread that reports tasks', async () => {
    const describe = async (tools: string[]) => {
      context = { ...context, tools };
      const listed = await rpc('tools/list');
      return listed.tools.find((tool: { name: string }) => tool.name === 'ask_human').description as string;
    };

    expect(await describe(['ask_human', 'report_task'])).toContain('blocks the task');
    expect(await describe(['ask_human'])).not.toContain('blocks the task');
  });

  it('registers a question through Core with the thread key', async () => {
    const result = await ask({ kind: 'decision', question: 'Which colour?', options: [{ label: 'Red' }, { label: 'Blue' }] });

    expect(result.content[0].text).toContain('Registered inbox item itm_1');
    expect(result.content[0].text).toContain('a = Red, b = Blue');
    expect(posted()[0].auth).toBe(`Bearer ${KEY}`);
    expect(posted()[0].body.operationId).toMatch(/^[a-f0-9-]{36}$/);
    expect(posted()[0].body.request).toMatchObject({
      type: 'decision', question: 'Which colour?', source: { key: expect.stringMatching(/^grimoire:conv-a:/) },
    });
  });

  it('asks in the name of its vault, so a synced copy of the conversation asks its own question', async () => {
    const keyOf = async (vaultId: string) => {
      context = { ...context, vaultId };
      await ask({ kind: 'task', question: 'Sign in.' });
      return posted()[posted().length - 1].body.request.source.key as string;
    };
    const first = await keyOf('pc-1');
    expect(await keyOf('pc-1')).toBe(first);
    expect(await keyOf('pc-2')).not.toBe(first);
  });

  it('says so when the question is kept in Core', async () => {
    answers['POST /tools/inbox/items'] = { status: 'queued', id: 'local1' };

    const result = await ask({ kind: 'task', question: 'Sign in.' });

    expect(result.isError).toBeUndefined();
    expect(result.content[0].text).toContain('not reached the inbox server yet');
  });

  it('refuses what breaks the rules without sending it', async () => {
    const result = await ask({ kind: 'decision', question: '' });

    expect(result.isError).toBe(true);
    expect(posted()).toEqual([]);
  });

  it('holds the thread and vault limits', async () => {
    context.openItems = Array.from({ length: 6 }, (_, index) => ({ id: `o${index}`, question: `q${index}` }));
    context.added = Array.from({ length: 4 }, (_, index) => ({ id: `n${index}`, sourceKey: 's', state: 'sent' }));

    expect((await ask({ kind: 'task', question: 'More.' })).content[0].text).toContain('already has 10 open');

    context.openItems = [];
    context.added = [];
    context.openInVault = 50;
    expect((await ask({ kind: 'task', question: 'More.' })).content[0].text).toContain('inbox is full');
    expect(posted()).toEqual([]);
  });

  it('answers a repeated question with the item already open', async () => {
    context.openItems = [{ id: 'itm_9', question: 'Sign in.' }];

    const result = await ask({ kind: 'task', question: 'Sign in.' });

    expect(result.content[0].text).toContain('already registered as inbox item itm_9');
    expect(posted()).toEqual([]);
  });

  it('withdraws, and reports an item that is not the thread’s', async () => {
    const withdraw = (id: string) => rpc('tools/call', { name: 'withdraw_human_request', arguments: { id } });

    expect((await withdraw('itm_1')).content[0].text).toContain('Withdrew inbox item itm_1');
    expect((await withdraw('itm_2')).isError).toBe(true);
  });

  it('forwards a thread tool to the plugin, and says when Obsidian is closed', async () => {
    const call = { name: 'start_thread', arguments: { role: 'r.md', message: 'm' } };

    expect((await rpc('tools/call', call)).content[0].text).toContain('Obsidian is closed');

    context.pluginServerUrl = `${baseUrl}/mcp?session=s`;
    answers['POST /mcp?session=s'] = { jsonrpc: '2.0', id: 1, result: { content: [{ type: 'text', text: 'Started.' }] } };
    expect((await rpc('tools/call', call)).content[0].text).toBe('Started.');
  });

  it('fails the call, not the server, when Core cannot be reached', async () => {
    const result = await ask({ kind: 'task', question: 'Sign in.' }, 'http://127.0.0.1:1');

    expect(result.isError).toBe(true);
  });
});
