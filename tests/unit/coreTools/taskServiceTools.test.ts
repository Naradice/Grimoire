import * as http from 'node:http';
import type { AddressInfo } from 'node:net';

import { callTaskServiceTool } from '@/coreTools/taskServiceTools';
import { handleToolMessage } from '@/coreTools/toolServer';

const KEY = 'k'.repeat(64);

describe('the Task service tools of a Core run', () => {
  let server: http.Server;
  let baseUrl: string;
  let relayed: { route: string; body: unknown }[];
  let reply: { status: number; body: unknown };

  beforeEach(async () => {
    relayed = [];
    reply = { status: 200, body: { result: { state: 'watching' } } };
    server = http.createServer((request, response) => {
      let body = '';
      request.on('data', chunk => { body += String(chunk); });
      request.on('end', () => {
        const route = `${request.method} ${request.url}`;
        let answer = reply;
        if (route === 'GET /tools/inbox/context') {
          answer = {
            status: 200,
            body: { tools: [], origin: { conversationId: 'c' }, openItems: [], openInVault: 0, added: [] },
          };
        } else if (route === 'GET /tools/service/tools') {
          answer = { status: 200, body: { tools: [{ name: 'await_review', readOnly: false }] } };
        } else {
          relayed.push({ route, body: JSON.parse(body) });
        }
        response.statusCode = answer.status;
        response.end(JSON.stringify(answer.body));
      });
    });
    await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
    baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  });

  afterEach(async () => {
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  });

  async function rpc(method: string, params?: unknown): Promise<any> {
    const line = JSON.stringify({ jsonrpc: '2.0', id: 1, method, params });
    const answer = await handleToolMessage(line, { coreUrl: () => baseUrl, key: KEY, now: () => new Date() });
    return JSON.parse(answer as string).result;
  }

  const call = () => rpc('tools/call', { name: 'await_review', arguments: { requestId: 'r1' } });

  it('offers them beside the thread’s own and relays a call', async () => {
    const { tools } = await rpc('tools/list');
    expect(tools.map((tool: { name: string }) => tool.name)).toContain('await_review');

    const result = await call();

    expect(result).toEqual({ content: [{ type: 'text', text: '{"state":"watching"}' }] });
    expect(relayed).toEqual([
      { route: 'POST /tools/service/call/await_review', body: { arguments: { requestId: 'r1' } } },
    ]);
  });

  it('passes on what Core says went wrong', async () => {
    reply = { status: 502, body: { error: { code: 'task_service_unknown', message: 'unknown' } } };

    expect(await call()).toEqual({ content: [{ type: 'text', text: 'task_service_unknown: unknown' }], isError: true });
  });

  it('tells a call that never left apart from one whose outcome is unknown', async () => {
    const failing = (code: string) => () => Promise.reject(Object.assign(new Error('x'), { code }));
    const text = async (code: string) =>
      (await callTaskServiceTool('await_review', {}, failing(code))).content[0];

    expect(await text('ECONNREFUSED')).toMatchObject({ text: expect.stringMatching(/^task_service_unreachable:/) });
    expect(await text('ECONNRESET')).toMatchObject({ text: expect.stringMatching(/^task_service_unknown:/) });
  });
});
