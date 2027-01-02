// One pass through the secretary's grant in an environment of its own: a debug build of Core on
// loopback, its synthetic provider (no model is asked), scripts/secretary-grant.cjs for the person
// and wordstation's compiled stdio relay for the secretary.
//
//   node scripts/eval/secretary-e2e.mjs --core <grimoire-core.exe> --relay <dist/secretaryCli.js> --dir <new folder>
//
// The synthetic provider calls no tool, so what a thread would report is said for it through Core's
// tool door, with a key registered straight in the throwaway database.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import fs from 'node:fs';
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
const relayScript = option('relay');
const dir = option('dir');
const grantScript = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'secretary-grant.cjs');
// Nothing of an earlier run, and nothing of the person's, is reused.
fs.mkdirSync(dir);
fs.mkdirSync(path.join(dir, 'Grimoire-next-dev', 'vault', 'work'), { recursive: true });
fs.mkdirSync(path.join(dir, 'Grimoire-next-dev', 'db'));
const dbFile = path.join(dir, 'Grimoire-next-dev', 'db', 'core.sqlite3');

const clean = Object.fromEntries(Object.entries(process.env)
  .filter(([name]) => !/^(GRIMOIRE|WORDSTATION|CLAUDE|ANTHROPIC|OPENAI|CODEX)/i.test(name)));
const coreToken = randomBytes(32).toString('hex');
const freePort = () => new Promise((resolve) => {
  const server = net.createServer().listen(0, '127.0.0.1', () => {
    const { port } = server.address();
    server.close(() => resolve(port));
  });
});
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const passed = [];
const step = (name) => { passed.push(name); process.stdout.write(`ok ${passed.length} ${name}\n`); };

const external = `127.0.0.1:${await freePort()}`;
const core = spawn(coreExe, ['127.0.0.1:0'], {
  env: {
    ...clean,
    LOCALAPPDATA: dir,
    GRIMOIRE_CORE_TOKEN: coreToken,
    GRIMOIRE_CORE_DB_PATH: dbFile,
    GRIMOIRE_CORE_A2A_LISTEN: external,
    GRIMOIRE_CORE_TEST_PLACE_RUNS: '1',
    GRIMOIRE_CORE_TEST_PAUSE: dir,
  },
  stdio: ['ignore', 'pipe', 'inherit'],
});
const relays = [];

try {
  const address = await new Promise((resolve, reject) => {
    readline.createInterface({ input: core.stdout }).once('line', resolve);
    core.once('exit', () => reject(new Error('Core did not start.')));
  });
  const http = async (url, token, method = 'GET', body) => {
    const response = await fetch(url, {
      method,
      headers: { Authorization: `Bearer ${token}`, ...(body ? { 'Content-Type': 'application/json' } : {}) },
      body: body && JSON.stringify(body),
    });
    return { status: response.status, body: await response.json().catch(() => null) };
  };
  const operator = async (method, route, body) => {
    const answer = await http(`http://${address}${route}`, coreToken, method, body);
    assert.ok(answer.status >= 200 && answer.status < 300, `${method} ${route}: ${answer.status} ${JSON.stringify(answer.body)}`);
    return answer.body;
  };
  const database = (work) => {
    const db = new DatabaseSync(dbFile, { timeout: 5000 });
    try { return work(db); } finally { db.close(); }
  };
  const until = async (what, done) => {
    for (const end = Date.now() + 30_000; Date.now() < end; await sleep(100)) {
      const value = await done();
      if (value) return value;
    }
    throw new Error(`Timed out waiting for ${what}.`);
  };
  /** What the agent on a thread would report, said through its tool door. */
  const report = async (thread, taskId, text) => {
    const key = randomBytes(32).toString('hex');
    const registered = database((db) => {
      db.prepare(`INSERT OR IGNORE INTO grimoire_tool_threads (thread_id, key, context, registered_at)
        VALUES (?, ?, ?, unixepoch() * 1000)`).run(thread, key, JSON.stringify({
        tools: ['get_task'], origin: { conversationId: 'x', providerId: 'x', threadTitle: 'x' }, openItems: [], openInVault: 0,
      }));
      return db.prepare('SELECT key FROM grimoire_tool_threads WHERE thread_id = ?').get(thread).key;
    });
    const answer = await http(`http://${address}/tools/tasks/report`, registered, 'POST',
      { operationId: `report-${taskId}`.slice(0, 120), taskId, state: 'TASK_STATE_COMPLETED', text });
    assert.equal(answer.status, 200, JSON.stringify(answer.body));
  };
  const threadOf = (taskId) => database((db) => db.prepare('SELECT serving_thread FROM tasks WHERE task_id = ?').get(taskId).serving_thread);
  const modeOn = (thread) => database((db) => db.prepare(
    'SELECT permission_mode FROM runs WHERE thread_id = ? ORDER BY rowid DESC LIMIT 1').get(thread)?.permission_mode);
  const runsOf = () => database((db) => db.prepare('SELECT COUNT(*) AS n FROM runs').get().n);

  // A project, the roles, and a project manager whose own thread has full access.
  await operator('PUT', '/a2a/settings', { enabled: true });
  await operator('POST', '/projects', { id: 'p1', name: 'P' });
  await operator('POST', '/profiles', { id: 'prof', name: 'Synthetic', providerId: 'acp-synthetic', permissionMode: 'read_only' });
  database((db) => db.prepare("UPDATE profiles SET provider_id = 'session-synthetic', permission_mode = 'full_access'").run());
  for (const [role, agent] of [['pm', 'pm-a'], ['developer', 'dev-a']]) {
    await operator('POST', '/roles', { id: role, name: role, defaultProfileId: 'prof' });
    await operator('POST', '/agents', { id: agent, name: agent, projectId: 'p1', roleId: role, status: 'active' });
  }
  await operator('PUT', '/a2a/roles/developer/instructions', { text: 'You are a developer.' });
  const pm = (await operator('POST', '/threads', { projectId: 'p1', agentId: 'pm-a' })).id;
  await operator('POST', `/threads/${pm}/runs`,
    { operationId: 'own-1', providerId: 'session-synthetic', prompt: 'hello', permissionMode: 'full_access' });
  await until("the person's turn", () => database((db) => db.prepare("SELECT 1 FROM runs WHERE status = 'completed'").get()));

  // The person authorizes the secretary with one command; the token goes to a file only.
  const connection = path.join(dir, 'core-connection.json');
  fs.writeFileSync(connection, JSON.stringify({ baseUrl: `http://${address}`, token: coreToken }), { mode: 0o600 });
  const termsFile = path.join(dir, 'terms.json');
  fs.writeFileSync(termsFile, JSON.stringify({
    expiresInSeconds: 3600,
    pmThreads: [{ name: 'pm', threadId: pm }],
    projects: [{ name: 'app', projectId: 'p1', workingFolder: 'work' }],
    developer: { roles: ['developer'], providers: [{ providerId: 'session-synthetic' }], permissionMode: 'full_access', maxOpen: 2, maxPerDay: 3 },
  }));
  const tokenFile = path.join(dir, 'secretary.token');
  const person = (...args) => {
    const done = spawnSync(process.execPath, [grantScript, ...args, '--connection', connection], { env: clean, encoding: 'utf8' });
    assert.equal(done.status, 0, done.stderr);
    return done.stdout;
  };
  const created = person('create', 'dot', '--terms', termsFile, '--token-file', tokenFile);
  const token = fs.readFileSync(tokenFile, 'utf8');
  assert.match(token, /^[0-9a-f]{64}$/);
  assert.ok(!created.includes(token) && !created.includes(coreToken));
  step('the grant is made by one command and no token is printed');

  const relay = (file) => {
    const child = spawn(process.execPath, [relayScript], {
      env: { ...clean, WORDSTATION_SECRETARY_URL: `http://${external}`, WORDSTATION_SECRETARY_TOKEN_FILE: file },
      stdio: ['pipe', 'pipe', 'inherit'],
    });
    relays.push(child);
    const waiting = [];
    readline.createInterface({ input: child.stdout }).on('line', (line) => waiting.shift()?.(line));
    let id = 0;
    return async (name, args = {}) => {
      const line = await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error(`No answer from the relay for ${name}.`)), 40_000);
        waiting.push((value) => { clearTimeout(timer); resolve(value); });
        child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: ++id, method: 'tools/call', params: { name, arguments: args } })}\n`);
      });
      assert.ok(!line.includes(token) && !line.includes(coreToken), 'a token is in an answer');
      const { result } = JSON.parse(line);
      return result.isError ? { error: result.content[0].text } : result.structuredContent;
    };
  };
  const dot = relay(tokenFile);
  assert.deepEqual((await dot('describe_grant')).to, ['pm']);

  // 1. Secretary -> the full access project manager -> reply.
  const sent = await dot('send_to_pm', { to: 'pm', text: 'what is left? [slow]', idempotencyKey: 'm1' });
  assert.ok(sent.taskId, JSON.stringify(sent));
  await until('the message to be taken', async () => (await dot('get_task', { taskId: sent.taskId })).state === 'TASK_STATE_WORKING');
  assert.equal(modeOn(pm), 'full_access');
  assert.equal((await dot('send_to_pm', { to: 'pm', text: 'what is left? [slow]', idempotencyKey: 'm1' })).taskId, sent.taskId);
  await report(pm, sent.taskId, 'two tasks are left');
  const replied = await dot('get_task', { taskId: sent.taskId });
  assert.equal(replied.reply, 'two tasks are left', JSON.stringify(replied));
  step('a message reaches the full access project manager once, which keeps its mode, and the reply is read');

  // 2. Secretary -> a new developer -> result.
  const started = await dot('start_developer', { project: 'app', role: 'developer', text: 'build it [slow]', idempotencyKey: 'd1' });
  assert.ok(started.taskId, JSON.stringify(started));
  await until('the developer to work', async () => (await dot('get_task', { taskId: started.taskId })).state === 'TASK_STATE_WORKING');
  const developer = threadOf(started.taskId);
  assert.notEqual(developer, pm);
  assert.equal(modeOn(developer), 'full_access');
  assert.equal((await dot('start_developer', { project: 'app', role: 'developer', text: 'build it [slow]', idempotencyKey: 'd1' })).taskId, started.taskId);
  await report(developer, started.taskId, 'built and tested');
  assert.equal((await dot('get_task', { taskId: started.taskId })).reply, 'built and tested');
  assert.equal((await dot('list_tasks')).tasks.length, 2);
  step('a developer is started once with full access without an approval of its own, and its result is read');

  // 3. Who has no grant can do neither.
  assert.match((await dot('send_to_pm', { to: 'other', text: 'x', idempotencyKey: 'no1' })).error, /secretary_not_allowed/);
  assert.match((await dot('start_developer', { project: 'elsewhere', role: 'developer', text: 'x', idempotencyKey: 'no2' })).error, /secretary_not_allowed/);
  await operator('POST', '/a2a/publications', { name: 'helper', description: 'Builds things', roleId: 'developer', providerId: 'acp-synthetic', permissionMode: 'read_only' });
  const ordinary = (await operator('POST', '/a2a/clients', { name: 'someone', publications: ['helper'] })).token;
  const ordinaryFile = path.join(dir, 'ordinary.token');
  fs.writeFileSync(ordinaryFile, ordinary, { mode: 0o600 });
  const runs = runsOf();
  const stranger = relay(ordinaryFile);
  assert.match((await stranger('send_to_pm', { to: 'pm', text: 'x', idempotencyKey: 'no3' })).error, /not_a_secretary/);
  assert.match((await stranger('start_developer', { project: 'app', role: 'developer', text: 'x', idempotencyKey: 'no4' })).error, /not_a_secretary/);
  const unknownFile = path.join(dir, 'unknown.token');
  fs.writeFileSync(unknownFile, randomBytes(32).toString('hex'), { mode: 0o600 });
  assert.match((await relay(unknownFile)('describe_grant')).error, /Not authorized/);
  // The secretary's token makes no grant, on either listener.
  const terms = JSON.parse(fs.readFileSync(termsFile, 'utf8'));
  assert.equal((await http(`http://${address}/a2a/secretaries`, token, 'POST', { name: 'dot2', grant: terms })).status, 401);
  assert.notEqual((await http(`http://${external}/a2a/secretaries`, token, 'POST', { name: 'dot2', grant: terms })).status, 200);
  assert.equal(runsOf(), runs);
  step('out of list targets, an ordinary client and an unknown token are refused and run nothing');

  // 4. Revocation stops the work and the token.
  const held = await dot('start_developer', { project: 'app', role: 'developer', text: 'long work [slow]', idempotencyKey: 'd2' });
  await until('it to work', async () => (await dot('get_task', { taskId: held.taskId })).state === 'TASK_STATE_WORKING');
  const heldThread = threadOf(held.taskId);
  // Renewal keeps the token and the work.
  person('change', 'dot', '--terms', termsFile);
  assert.ok(person('list').includes('dot'));
  assert.equal((await dot('get_task', { taskId: held.taskId })).state, 'TASK_STATE_WORKING');
  person('revoke', 'dot');
  // Turns whose task had already been reported are still held by the synthetic provider; only this one matters.
  await until('its run to stop', () => database((db) => db.prepare(
    "SELECT COUNT(*) AS n FROM runs WHERE thread_id = ? AND status IN ('queued', 'running')").get(heldThread).n === 0));
  assert.equal((await operator('GET', `/a2a/tasks/${held.taskId}`)).task.status.state, 'TASK_STATE_CANCELED');
  const after = runsOf();
  assert.match((await dot('send_to_pm', { to: 'pm', text: 'x', idempotencyKey: 'after' })).error, /Not authorized/);
  assert.match((await dot('start_developer', { project: 'app', role: 'developer', text: 'x', idempotencyKey: 'after2' })).error, /Not authorized/);
  assert.equal(runsOf(), after);
  const audit = person('audit', 'dot');
  for (const word of ['send', 'start', 'revoke', 'stop']) assert.ok(audit.includes(word), `${word} is not in the audit`);
  assert.ok(!audit.includes(token) && !audit.includes(coreToken));
  step('revocation stops the running developer, ends the token, and the audit has it all');

  process.stdout.write(`passed ${passed.length}/5\n`);
} finally {
  for (const child of relays) child.kill();
  core.kill();
}
