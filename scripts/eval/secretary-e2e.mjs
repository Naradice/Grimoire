// A standing secretary end to end, in an environment of its own: a debug build of Core on loopback
// with its synthetic provider (no model is asked), scripts/secretary.cjs for the person, and
// scripts/secretary-mcp.cjs spoken to over stdio as an AI client does.
//
//   node scripts/eval/secretary-e2e.mjs --core <grimoire-core.exe, a debug build> --dir <new folder>
//
// The synthetic provider calls no tool, so what an agent would report is said for it at Core's tool
// door, with the key Core gives for its thread.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import readline from 'node:readline';
import { DatabaseSync } from 'node:sqlite';
import { fileURLToPath } from 'node:url';

const option = (name) => {
  const at = process.argv.indexOf(`--${name}`);
  if (at < 0 || !process.argv[at + 1]) throw new Error(`--${name} is needed.`);
  return path.resolve(process.argv[at + 1]);
};
const coreExe = option('core');
const dir = option('dir');
const scripts = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');
// Nothing of an earlier run, and nothing of the person's, is reused.
fs.mkdirSync(dir);
fs.mkdirSync(path.join(dir, 'Grimoire-next-dev', 'vault', 'work'), { recursive: true });
fs.mkdirSync(path.join(dir, 'Grimoire-next-dev', 'db'));
const dbFile = path.join(dir, 'Grimoire-next-dev', 'db', 'core.sqlite3');

const clean = Object.fromEntries(Object.entries(process.env)
  .filter(([name]) => !/^(GRIMOIRE|WORDSTATION|CLAUDE|ANTHROPIC|OPENAI|CODEX)/i.test(name)));
const coreToken = randomBytes(32).toString('hex');
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const passed = [];
const step = (name) => { passed.push(name); process.stdout.write(`ok ${passed.length} ${name}\n`); };
const until = async (what, done) => {
  for (const end = Date.now() + 30_000; Date.now() < end; await sleep(100)) {
    const value = await done();
    if (value) return value;
  }
  throw new Error(`Timed out waiting for ${what}.`);
};

// Stands in for the inbox server of the person: takes what is posted, and has nothing to say.
const inbox = http.createServer((request, response) => {
  request.resume();
  request.on('end', () => { response.writeHead(200, { 'Content-Type': 'application/json' }); response.end('{"items":[]}'); });
});
await new Promise((resolve) => inbox.listen(0, '127.0.0.1', resolve));
const inboxToken = path.join(dir, 'inbox-token');
fs.writeFileSync(inboxToken, 'inbox-test-token');
const port = await new Promise((resolve) => {
  const server = net.createServer().listen(0, '127.0.0.1', () => {
    const found = server.address().port;
    server.close(() => resolve(found));
  });
});
const address = `http://127.0.0.1:${port}`;

const children = new Set();
async function startCore() {
  const core = spawn(coreExe, [`127.0.0.1:${port}`], {
    env: {
      ...clean,
      LOCALAPPDATA: dir,
      GRIMOIRE_CORE_TOKEN: coreToken,
      GRIMOIRE_CORE_DB_PATH: dbFile,
      GRIMOIRE_CORE_TEST_PLACE_RUNS: '1',
      GRIMOIRE_CORE_WORDSTATION_URL: `http://127.0.0.1:${inbox.address().port}`,
      GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE: inboxToken,
    },
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  children.add(core);
  await new Promise((resolve, reject) => {
    readline.createInterface({ input: core.stdout }).once('line', resolve);
    core.once('exit', () => reject(new Error('Core did not start.')));
  });
  return core;
}
const ended = (child) => new Promise((resolve) => {
  if (child.exitCode !== null || child.signalCode !== null) resolve();
  child.once('exit', resolve);
});
const asked = async (route, token, method = 'GET', body) => {
  const response = await fetch(`${address}${route}`, {
    method,
    headers: { Authorization: `Bearer ${token}`, ...(body ? { 'Content-Type': 'application/json' } : {}) },
    body: body && JSON.stringify(body),
  });
  return { status: response.status, body: await response.json().catch(() => null) };
};
const operator = async (method, route, body) => {
  const answer = await asked(route, coreToken, method, body);
  assert.ok(answer.status >= 200 && answer.status < 300, `${method} ${route}: ${answer.status} ${JSON.stringify(answer.body)}`);
  return answer.body;
};
/** What the agent on a thread would say of its task, through its tool door. */
const report = async (threadId, taskId, text) => {
  const { key } = await operator('PUT', `/threads/${threadId}/grimoire-tools`,
    { tools: ['get_task'], origin: { conversationId: 'x', providerId: 'x', threadTitle: 'x' }, openItems: [], openInVault: 0 });
  const answer = await asked('/tools/tasks/report', key, 'POST',
    { operationId: `report-${taskId}`.slice(0, 120), taskId, state: 'TASK_STATE_COMPLETED', text });
  assert.equal(answer.status, 200, JSON.stringify(answer.body));
};
const person = (...args) => spawnSync(process.execPath, [path.join(scripts, 'secretary.cjs'), ...args, '--connection', connection],
  { env: clean, encoding: 'utf8' });
const connection = path.join(dir, 'core-connection.json');

/** An AI client's side of one stdio session: starts the server, shakes hands and calls tools. */
async function session(file) {
  const child = spawn(process.execPath, [path.join(scripts, 'secretary-mcp.cjs'), file],
    { env: clean, stdio: ['pipe', 'pipe', 'inherit'] });
  children.add(child);
  const waiting = new Map();
  readline.createInterface({ input: child.stdout }).on('line', (line) => {
    const message = JSON.parse(line);
    waiting.get(message.id)?.(message);
    waiting.delete(message.id);
  });
  let id = 0;
  const request = async (method, params) => {
    id += 1;
    const answer = new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`No answer to ${method}.`)), 60_000);
      waiting.set(id, (value) => { clearTimeout(timer); resolve(value); });
    });
    child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
    const { result, error } = await answer;
    if (error) throw new Error(error.message);
    return result;
  };
  const { protocolVersion } = await request('initialize',
    { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'e2e', version: '1' } });
  assert.equal(protocolVersion, '2025-06-18');
  child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
  const use = async (name, args = {}) => (await request('tools/call', { name, arguments: args })).structuredContent;
  use.tools = async () => (await request('tools/list', {})).tools.map(({ name }) => name);
  use.kill = async () => { child.kill('SIGKILL'); await ended(child); };
  return use;
}

try {
  let core = await startCore();
  // A project, its roles and agents, and a project manager whose own thread has full access.
  await operator('PUT', '/a2a/settings', { enabled: true, allowFullAccess: true });
  await operator('POST', '/projects', { id: 'p1', name: 'P' });
  await operator('POST', '/projects', { id: 'p2', name: 'Other' });
  await operator('POST', '/profiles', { id: 'prof', name: 'Synthetic', providerId: 'acp-synthetic', permissionMode: 'read_only' });
  for (const [role, agent] of [['pm', 'pm-a'], ['developer', 'dev-a']]) {
    await operator('POST', '/roles', { id: role, name: role, defaultProfileId: 'prof' });
    await operator('POST', '/agents', { id: agent, name: agent, projectId: 'p1', roleId: role, status: 'active' });
  }
  await operator('PUT', '/a2a/roles/developer/instructions', { text: 'You are a developer.' });
  // The provider of tests that keeps a session has no door for the person to choose it by.
  core.kill();
  await ended(core);
  const db = new DatabaseSync(dbFile);
  db.prepare("UPDATE profiles SET provider_id = 'session-synthetic', permission_mode = 'full_access'").run();
  db.close();
  core = await startCore();
  const pm = (await operator('POST', '/threads', { projectId: 'p1', agentId: 'pm-a' })).id;
  await operator('POST', `/threads/${pm}/runs`,
    { operationId: 'own-1', providerId: 'session-synthetic', prompt: 'we chose blue', permissionMode: 'full_access' });

  // The person registers the secretary.
  fs.writeFileSync(connection, JSON.stringify({ baseUrl: address, token: coreToken }), { mode: 0o600 });
  const client = path.join(dir, 'dot.json');
  const registered = person('register', 'dot', '--client', client, '--projects', 'p1');
  assert.equal(registered.status, 0, registered.stderr);
  const { token } = JSON.parse(fs.readFileSync(client, 'utf8'));
  assert.ok(!registered.stdout.includes(token) && !registered.stdout.includes(coreToken));
  let dot = await session(client);
  assert.equal((await dot.tools()).length, 13);
  assert.deepEqual((await dot('describe_access')).projects, ['p1']);
  step('1: a registered secretary connects over stdio');

  const talked = await until("the person's turn", async () => {
    const found = await dot('read_conversation', { threadId: pm });
    return found.turns[0]?.status === 'completed' && found;
  });
  assert.equal(talked.turns[0].said, 'we chose blue');
  assert.deepEqual((await dot('list_projects')).projects, [{ projectId: 'p1', name: 'P' }]);
  const agents = (await dot('list_agents')).agents;
  assert.equal(agents.find(({ agentId }) => agentId === 'pm-a').threads[0].permissionMode, 'full_access');
  assert.deepEqual((await dot('list_tasks')).tasks, []);
  step('2: projects, agents, a conversation and tasks are read');

  const question = { agentId: 'pm-a', text: 'どこまで進みましたか [slow]', idempotencyKey: 'm1' };
  const said = await dot('send_message', question);
  await until('the project manager to take it up', async () => (await dot('get_task', { taskId: said.taskId })).state === 'TASK_STATE_WORKING');
  await report(pm, said.taskId, '半分まで進みました');
  const answered = await dot('get_task', { taskId: said.taskId, waitSeconds: 10 });
  assert.equal(answered.reply, '半分まで進みました');
  const [turn] = (await dot('read_conversation', { threadId: pm, limit: 1 })).turns;
  assert.match(turn.said, /どこまで進みましたか/);
  assert.deepEqual([answered.state, answered.threadId], ['TASK_STATE_COMPLETED', pm]);
  assert.equal((await dot('send_message', question)).taskId, said.taskId);
  step('3: a project manager with full access is asked once and answers');

  const developer = await dot('start_agent', { projectId: 'p1', roleId: 'developer', text: 'build it [slow]', idempotencyKey: 'd1' });
  await until('the developer to work', async () => (await dot('get_task', { taskId: developer.taskId })).state === 'TASK_STATE_WORKING');
  const { threadId: made } = await dot('get_task', { taskId: developer.taskId });
  assert.notEqual(made, pm);
  step('4: a developer is started as Core\'s own settings say');

  const waiting = dot('get_task', { taskId: developer.taskId, waitSeconds: 20 });
  await report(made, developer.taskId, 'built and tested');
  assert.equal((await waiting).reply, 'built and tested');
  const given = await dot('create_task', { agentId: 'dev-a', text: 'check it [slow]', idempotencyKey: 't1' });
  await until('the task to be worked on', async () => (await dot('get_task', { taskId: given.taskId })).state === 'TASK_STATE_WORKING');
  step('5: a task is given and its progress and result are read');

  // The server is killed, not closed: nothing of the work is in it.
  await dot.kill();
  await sleep(1500);
  assert.equal((await operator('GET', `/a2a/tasks/${given.taskId}`)).task.status.state, 'TASK_STATE_WORKING');
  dot = await session(client);
  const seen = await dot('get_task', { taskId: given.taskId });
  assert.equal(seen.state, 'TASK_STATE_WORKING');
  await report(seen.threadId, given.taskId, 'checked');
  assert.equal((await dot('get_task', { taskId: given.taskId })).reply, 'checked');
  step('6: work goes on while the secretary is gone, and is found again');

  const stopped = await dot('create_task', { agentId: 'dev-a', text: 'not this [slow]', idempotencyKey: 't2' });
  await until('it to be worked on', async () => (await dot('get_task', { taskId: stopped.taskId })).state === 'TASK_STATE_WORKING');
  assert.equal((await dot('cancel_task', { taskId: stopped.taskId })).state, 'TASK_STATE_CANCELED');
  step('9: the secretary cancels a task');

  // Out of reach, and another token.
  assert.equal((await dot('start_agent', { projectId: 'p2', roleId: 'developer', text: 'x', idempotencyKey: 'no' })).error, 'unknown_project');
  const readerFile = path.join(dir, 'reader.json');
  assert.equal(person('register', 'reader', '--client', readerFile, '--operations', 'read').status, 0);
  const reader = await session(readerFile);
  assert.ok((await reader('list_tasks')).tasks.length > 0);
  assert.equal((await reader('send_message', { threadId: pm, text: 'x', idempotencyKey: 'no' })).error, 'operation_not_allowed');
  const strangerFile = path.join(dir, 'stranger.json');
  fs.writeFileSync(strangerFile, JSON.stringify({ name: 'x', baseUrl: address, token: randomBytes(32).toString('hex') }));
  assert.equal((await (await session(strangerFile))('list_projects')).error, 'unauthenticated');
  assert.equal((await asked('/a2a/secretaries', token, 'POST', { name: 'more' })).status, 401);
  assert.equal((await asked(`/a2a/settings`, token, 'PUT', { enabled: true, allowFullAccess: true })).status, 401);
  step('10: what was not given is refused, and so is who is not registered');

  const last = await dot('start_agent', { projectId: 'p1', roleId: 'developer', text: 'long work [slow]', idempotencyKey: 'd2' });
  await until('it to work', async () => (await dot('get_task', { taskId: last.taskId })).state === 'TASK_STATE_WORKING');
  const { threadId: lastThread } = await dot('get_task', { taskId: last.taskId });
  const removed = person('remove', 'dot');
  assert.equal(removed.status, 0, removed.stderr);
  assert.deepEqual(JSON.parse(removed.stdout).stillOpen.map(({ taskId }) => taskId), [last.taskId]);
  for (const [tool, args] of [['list_tasks', {}], ['get_task', { taskId: last.taskId }], ['send_message', { threadId: pm, text: 'x', idempotencyKey: 'later' }]]) {
    assert.equal((await dot(tool, args)).error, 'secretary_removed');
  }
  step('7: once removed, the secretary is refused');

  await sleep(1500);
  const taskOf = async () => (await operator('GET', `/a2a/tasks/${last.taskId}`)).task.status.state;
  assert.equal(await taskOf(), 'TASK_STATE_WORKING');
  await report(lastThread, last.taskId, 'done all the same');
  assert.equal(await taskOf(), 'TASK_STATE_COMPLETED');
  step('8: what it had asked for goes on to its end');

  const audit = person('audit', 'dot').stdout;
  for (const word of ['register', 'message', 'start', 'cancel', 'remove']) assert.ok(audit.includes(word), `${word} is not in the audit`);
  assert.ok(!audit.includes(token) && !audit.includes(coreToken));
  process.stdout.write(`passed ${passed.length}/10\n`);
} finally {
  for (const child of children) child.kill();
  inbox.close();
  inbox.closeAllConnections();
}
