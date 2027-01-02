const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const readline = require('node:readline');
const { test } = require('node:test');
const { main } = require('../../../scripts/secretary.cjs');
const { LONGEST_WAIT_S, REQUEST_TIMEOUT_MS } = require('../../../scripts/secretary-mcp.cjs');

const SCRIPT = path.join(__dirname, '../../../scripts/secretary-mcp.cjs');
const TOKEN = 'a'.repeat(64);

/** A Core that answers what it is told to, and a secretary's MCP server started with a file for it. */
async function fixture(t, answer) {
  const asked = [];
  const core = http.createServer((request, response) => {
    let body = '';
    request.on('data', (chunk) => { body += chunk; });
    request.on('end', async () => {
      const one = { method: request.method, url: request.url, token: request.headers.authorization, body: body && JSON.parse(body) };
      asked.push(one);
      const [status, value] = await answer(one, asked.length);
      response.writeHead(status, { 'Content-Type': 'application/json' });
      response.end(JSON.stringify(value));
    });
  });
  await new Promise((resolve) => core.listen(0, '127.0.0.1', resolve));
  const baseUrl = `http://127.0.0.1:${core.address().port}`;
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'secretary-mcp-'));
  const file = path.join(dir, 'secretary.json');
  const keep = (client) => fs.writeFileSync(file, JSON.stringify({ name: 'dot', baseUrl, token: TOKEN, ...client }));
  keep({});
  const child = spawn(process.execPath, [SCRIPT, file], { stdio: ['pipe', 'pipe', 'pipe'] });
  const lines = [];
  const readers = [];
  readline.createInterface({ input: child.stdout }).on('line', (line) => (readers.length > 0 ? readers.shift()(line) : lines.push(line)));
  const next = async () => JSON.parse(lines.shift() ?? await new Promise((resolve) => readers.push(resolve)));
  const send = (message) => child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', ...message })}\n`);
  let id = 0;
  const call = async (name, args) => {
    send({ id: id += 1, method: 'tools/call', params: { name, arguments: args } });
    const { result, error } = await next();
    return error ?? { ...result.structuredContent, isError: result.isError === true };
  };
  t.after(() => {
    child.kill();
    core.close();
    core.closeAllConnections();
    fs.rmSync(dir, { recursive: true });
  });
  return { asked, baseUrl, call, child, core, dir, file, keep, next, send };
}

test('a client is answered in its version and told of the tools', async (t) => {
  const { send, next, child } = await fixture(t, () => [200, {}]);
  for (const [wanted, given] of [['2025-06-18', '2025-06-18'], ['2024-11-05', '2024-11-05'], ['2099-01-01', '2025-11-25']]) {
    send({ id: 'i', method: 'initialize', params: { protocolVersion: wanted, capabilities: {}, clientInfo: { name: 't', version: '1' } } });
    const { result } = await next();
    assert.equal(result.protocolVersion, given);
    assert.ok(result.capabilities.tools && result.instructions.includes('idempotencyKey'));
  }
  send({ method: 'notifications/initialized' });
  send({ id: 2, method: 'ping' });
  assert.deepEqual(await next(), { jsonrpc: '2.0', id: 2, result: {} });
  send({ id: 3, method: 'tools/list' });
  const { result: { tools } } = await next();
  assert.deepEqual(tools.map(({ name }) => name), ['describe_access', 'list_projects', 'list_roles', 'list_agents', 'read_conversation',
    'send_message', 'start_agent', 'create_task', 'list_tasks', 'get_task', 'reply_to_task', 'cancel_task', 'list_waiting_for_person']);
  for (const { inputSchema } of tools) assert.equal(inputSchema.additionalProperties, false);
  send({ id: 4, method: 'resources/list' });
  assert.equal((await next()).error.code, -32601);
  send({ id: 5, method: 'tools/call', params: { name: 'approve' } });
  assert.equal((await next()).error.code, -32602);
  child.stdin.write('not json\n');
  assert.equal((await next()).error.code, -32700);
});

test('each call is one request of Core, in the secretary\'s name', async (t) => {
  const { asked, call } = await fixture(t, () => [200, { ok: true }]);
  const work = { text: 'build', idempotencyKey: 'k1' };
  for (const [tool, args, method, url, body] of [
    ['describe_access', {}, 'GET', '/secretary'],
    ['list_projects', {}, 'GET', '/secretary/projects'],
    ['list_roles', {}, 'GET', '/secretary/roles'],
    ['list_agents', { projectId: 'p 1&x' }, 'GET', '/secretary/agents?projectId=p%201%26x'],
    ['read_conversation', { threadId: '../tasks', limit: 5 }, 'GET', '/secretary/threads/..%2Ftasks?limit=5'],
    ['send_message', { threadId: 't', ...work }, 'POST', '/secretary/messages', { threadId: 't', ...work }],
    ['start_agent', { projectId: 'p', roleId: 'r', ...work }, 'POST', '/secretary/agents', { projectId: 'p', roleId: 'r', ...work }],
    ['create_task', { agentId: 'a', model: 'm', ...work }, 'POST', '/secretary/tasks', { agentId: 'a', model: 'm', ...work }],
    ['list_tasks', { open: true, mine: false }, 'GET', '/secretary/tasks?open=true'],
    ['get_task', { taskId: 'k' }, 'GET', '/secretary/tasks/k'],
    ['reply_to_task', { taskId: 'k', ...work }, 'POST', '/secretary/tasks/k/messages', work],
    ['cancel_task', { taskId: 'k' }, 'POST', '/secretary/tasks/k/cancel', {}],
    ['list_waiting_for_person', {}, 'GET', '/secretary/waiting'],
  ]) {
    assert.deepEqual(await call(tool, args), { ok: true, isError: false }, tool);
    assert.deepEqual(asked.pop(), { method, url, token: `Bearer ${TOKEN}`, body: body ?? '' }, tool);
  }
  for (const [tool, args] of [['get_task', {}], ['get_task', { taskId: '' }], ['get_task', { taskId: 'k', waitSeconds: 1.5 }],
    ['get_task', { taskId: 'k', waitSeconds: 500 }], ['cancel_task', { taskId: 'k', force: true }], ['send_message', { threadId: 't', text: 'x' }]]) {
    const refused = await call(tool, args);
    assert.deepEqual([refused.isError, refused.error], [true, 'invalid_arguments'], tool);
  }
  assert.equal(asked.length, 0);
});

test('a refusal is said in words, and no token is ever in an answer', async (t) => {
  let answer = [401, { error: 'secretary_removed' }];
  const { call, core, keep, file } = await fixture(t, () => answer);
  const removed = await call('list_projects', {});
  assert.deepEqual([removed.isError, removed.error], [true, 'secretary_removed']);
  assert.match(removed.message, /removed this registration/);
  answer = [500, { error: 'surprise' }];
  assert.match((await call('list_projects', {})).message, /surprise/);
  answer = [200, { text: `it is ${TOKEN}` }];
  assert.equal((await call('list_projects', {})).text, 'it is [removed]');
  for (const wrong of [{ baseUrl: 'http://192.0.2.1:80' }, { baseUrl: 'https://127.0.0.1' }]) {
    keep(wrong);
    assert.equal((await call('list_projects', {})).error, 'no_answer');
  }
  fs.writeFileSync(file, '{}');
  assert.equal((await call('list_projects', {})).error, 'no_client_file');
  keep({});
  core.close();
  core.closeAllConnections();
  const gone = await call('send_message', { threadId: 't', text: 'x', idempotencyKey: 'k' });
  assert.match(gone.message, /not running/);
});

test('a wait ends when the task changes, is given up by the client, and holds up no other call', async (t) => {
  let state = 'TASK_STATE_WORKING';
  const { asked, call, send, next, child } = await fixture(t, ({ url }) => [200, url.includes('/tasks/') ? { state, ended: false } : { projects: [] }]);
  send({ id: 'w1', method: 'tools/call', params: { name: 'get_task', arguments: { taskId: 'k', waitSeconds: 30 } } });
  assert.deepEqual((await call('list_projects', {})).projects, []);
  state = 'TASK_STATE_COMPLETED';
  const done = await next();
  assert.deepEqual([done.id, done.result.structuredContent.state], ['w1', state]);

  send({ id: 'w2', method: 'tools/call', params: { name: 'get_task', arguments: { taskId: 'k', waitSeconds: 30 } } });
  const before = asked.length;
  while (asked.length === before) await new Promise((resolve) => setTimeout(resolve, 10));
  send({ method: 'notifications/cancelled', params: { requestId: 'w2' } });
  send({ id: 'after', method: 'ping' });
  assert.equal((await next()).id, 'after');

  send({ id: 'w3', method: 'tools/call', params: { name: 'get_task', arguments: { taskId: 'k', waitSeconds: 30 } } });
  const ended = new Promise((resolve) => child.once('exit', resolve));
  child.stdin.end();
  assert.equal(await ended, 0);
  assert.ok(asked.every(({ method }) => method === 'GET'), 'nothing is asked of Core when a client goes');
});

test('it serves a relay that keeps one process for every session and gives a call 120 seconds', async (t) => {
  assert.ok(LONGEST_WAIT_S * 1000 + REQUEST_TIMEOUT_MS < 100_000);
  const { send, next, call } = await fixture(t, () => [200, { projects: [] }]);
  // A call before any handshake, and one handshake after another on the same pipes.
  assert.deepEqual((await call('list_projects', {})).projects, []);
  for (let session = 0; session < 3; session += 1) {
    send({ id: 0, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 't', version: '1' } } });
    assert.equal((await next()).result.protocolVersion, '2025-06-18');
    assert.deepEqual((await call('list_projects', {})).projects, []);
  }
});

test('both scripts need nothing but Node and each other', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'secretary-alone-'));
  try {
    for (const name of ['secretary-mcp.cjs', 'secretary.cjs']) {
      fs.copyFileSync(path.join(__dirname, '../../../scripts', name), path.join(dir, name));
      const { status, stderr } = spawnSync(process.execPath, [path.join(dir, name)], { encoding: 'utf8' });
      assert.equal(status, 1);
      assert.match(stderr, /^Usage: secretary/);
    }
  } finally {
    fs.rmSync(dir, { recursive: true });
  }
});

test('the person\'s tool keeps a token in the client file only, and writes over no other file', async (t) => {
  const tokens = ['b'.repeat(64), 'c'.repeat(64)];
  const { asked, baseUrl, dir } = await fixture(t, ({ url, method }) => {
    if (method === 'GET') return [200, { secretaries: [] }];
    if (url.endsWith('/two')) return [404, { error: 'not_found' }];
    return [200, { name: 'dot', ...(method === 'POST' ? { token: tokens.shift() } : {}) }];
  });
  const connection = path.join(dir, 'core-connection.json');
  fs.writeFileSync(connection, JSON.stringify({ baseUrl, token: 'core' }));
  const client = path.join(dir, 'dot.json');
  let printed = '';
  const run = (...args) => main([...args, '--connection', connection], { write: (chunk) => { printed += chunk; } });
  await run('register', 'dot', '--client', client, '--projects', 'p1, p2');
  assert.deepEqual(asked.pop().body, { name: 'dot', access: { projects: ['p1', 'p2'] } });
  assert.deepEqual(JSON.parse(fs.readFileSync(client, 'utf8')), { name: 'dot', baseUrl, token: 'b'.repeat(64) });
  await assert.rejects(run('register', 'dot', '--client', client), { code: 'EEXIST' });
  await assert.rejects(run('renew', 'two', '--client', client), /not this secretary/);
  await run('renew', 'dot', '--client', client);
  assert.equal(JSON.parse(fs.readFileSync(client, 'utf8')).token, 'c'.repeat(64));
  await run('change', 'dot', '--operations', 'read');
  assert.deepEqual(asked.pop().body, { access: { operations: ['read'] } });
  await run('remove', 'dot');
  await run('list');
  await assert.rejects(run('remove', 'two'), /404: not_found/);
  for (const wrong of [['register', 'dot'], ['list', 'dot'], ['remove'], ['change', 'dot', '--client', client], ['approve', 'dot']]) {
    await assert.rejects(run(...wrong), /Usage/);
  }
  assert.ok(!/b{64}|c{64}|"core"/.test(printed), printed);
  assert.deepEqual(fs.readdirSync(dir).sort(), ['core-connection.json', 'dot.json', 'secretary.json']);
});
