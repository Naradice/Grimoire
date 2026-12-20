// A Claude worker that calls no model: it speaks Core's frames and does what markers in a prompt say.
import { spawn } from 'node:child_process';
import { appendFileSync, existsSync, readFileSync, writeFileSync } from 'node:fs';
import { createInterface } from 'node:readline';

const HOME = process.env.GRIMOIRE_EVAL_HOME;
const send = frame => process.stdout.write(`${JSON.stringify(frame)}\n`);
const log = entry => appendFileSync(`${HOME}/turns.ndjson`, `${JSON.stringify({ at: Date.now(), pid: process.pid, ...entry })}\n`);
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const session = `fake-${process.pid}-${Date.now().toString(36)}`;
let calls = 0;

async function mcp(config) {
  const child = spawn(config.command, config.args ?? [], { env: { ...process.env, ...config.env }, stdio: ['pipe', 'pipe', 'inherit'] });
  const waiting = new Map();
  createInterface({ input: child.stdout }).on('line', line => {
    const message = JSON.parse(line);
    waiting.get(message.id)?.(message);
  });
  let next = 0;
  const request = (method, params) => new Promise((resolve, reject) => {
    const id = ++next;
    const timer = setTimeout(() => reject(new Error(`${method} timed out`)), 30_000);
    waiting.set(id, message => { clearTimeout(timer); resolve(message); });
    child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
  });
  await request('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'fake', version: '1' } });
  child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
  const listed = (await request('tools/list', {})).result?.tools ?? [];
  return { names: listed.map(tool => tool.name), call: async (name, args) => (await request('tools/call', { name, arguments: args })).result, end: () => child.kill() };
}

async function tools(frame) {
  const clients = [];
  for (const [name, config] of Object.entries(frame.mcpServers ?? {})) {
    if (!config.command) continue;
    try { clients.push({ server: name, ...(await mcp(config)) }); } catch (error) { log({ event: 'mcp-failed', server: name, error: String(error) }); }
  }
  return {
    list: () => clients.map(client => ({ server: client.server, tools: client.names })),
    async call(name, args) {
      const client = clients.find(entry => entry.names.includes(name));
      if (!client) return { isError: true, content: [{ type: 'text', text: `no ${name} tool` }] };
      const id = `tool-${++calls}-${Date.now()}`;
      send({ type: 'activity', event: { kind: 'tool_use', id, name: `mcp__${client.server}__${name}`, input: args } });
      const result = await client.call(name, args);
      const content = (result?.content ?? []).map(part => part.text ?? '').join('\n');
      send({ type: 'activity', event: { kind: 'tool_result', id, content, isError: result?.isError === true } });
      log({ event: 'tool', threadId: frame.threadId, name, args, isError: result?.isError === true, content });
      return result;
    },
    end: () => clients.forEach(client => client.end()),
  };
}

/** A marker acts once per thread, so a wake that quotes it does nothing again. */
function marker(frame, pattern) {
  const found = frame.prompt.match(pattern);
  if (!found) return null;
  const once = `${HOME}/once-${Buffer.from(`${frame.threadId}|${found[0]}`).toString('base64url').slice(-120)}`;
  if (existsSync(once)) return null;
  writeFileSync(once, '');
  return found;
}

const decisions = new Map();
/** Asks Core for the person's approval, as the real worker does, and waits for it. */
function approval(command) {
  const requestId = `fake-approval-${++calls}`;
  send({ type: 'can_use_tool', requestId, toolName: 'Bash', input: { command } });
  return new Promise(resolve => decisions.set(requestId, resolve));
}
const asking = threadId => `${HOME}/asking-${Buffer.from(threadId).toString('base64url').slice(-120)}`;

/**
 * A scenario's playbook, `play.json`: the first rule whose `has` texts are all in the prompt, and whose `lacks`
 * texts are not, makes its tool calls, once per thread. In the arguments `{task}` is the task the wake names,
 * `{own}` the task this thread was first given, and `{Name}` the agent the role words call `Name`.
 */
function playbook(frame) {
  const file = `${HOME}/play.json`;
  if (!existsSync(file)) return null;
  const key = Buffer.from(frame.threadId).toString('base64url').slice(-120);
  const known = `${HOME}/known-${key}.json`;
  const kept = existsSync(known) ? JSON.parse(readFileSync(known, 'utf8')) : { agents: {}, own: null, done: [] };
  for (const [, id, name] of frame.prompt.matchAll(/(agent-[\w-]+) \((\w+)\)/g)) kept.agents[name] = id;
  const task = frame.prompt.match(/\[Grimoire task (task-[\w-]+)\]/)?.[1] ?? null;
  if (task && !kept.own && !frame.prompt.includes('You asked:')) kept.own = task;
  const rules = JSON.parse(readFileSync(file, 'utf8'));
  const at = rules.findIndex((rule, index) => !kept.done.includes(index)
    && rule.has.every(text => frame.prompt.includes(text))
    && !(rule.lacks ?? []).some(text => frame.prompt.includes(text)));
  if (at >= 0) kept.done.push(at);
  writeFileSync(known, JSON.stringify(kept));
  if (at < 0) return null;
  const values = { ...kept.agents, task, own: kept.own };
  const fill = value => JSON.parse(JSON.stringify(value).replace(/\{(\w+)\}/g, (whole, name) => values[name] ?? whole));
  return fill(rules[at].calls);
}

async function turn(frame) {
  log({ event: 'turn', turnId: frame.turnId, threadId: frame.threadId, resume: frame.resumeSessionId ?? null,
    model: frame.model ?? null, reasoning: frame.reasoning ?? null, permissionMode: frame.permissionMode, servers: Object.keys(frame.mcpServers ?? {}), prompt: frame.prompt });
  send({ type: 'session_bound', sessionId: frame.resumeSessionId ?? session });
  const say = text => send({ type: 'delta', text });
  const hands = await tools(frame);
  log({ event: 'tools', threadId: frame.threadId, listed: hands.list() });
  const played = playbook(frame);
  if (played) {
    for (let [name, args] of played) {
      // A thread started by the plugin is not told its task's id in its prompt, so `{own}` is looked up.
      if (args.taskId === '{own}') {
        const listed = await hands.call('list_tasks', {});
        args = { ...args, taskId: listed?.content?.[0]?.text?.match(/task-[\w-]+/)?.[0] };
      }
      await hands.call(name, args);
    }
    say('Played.');
    hands.end();
    send({ type: 'turn_complete', sessionId: frame.resumeSessionId ?? session, liveTasks: [] });
    return;
  }
  const spawnOrder = marker(frame, /\[\[spawn ([^\]]+)\]\]/);
  const childWork = frame.prompt.includes('You asked:') ? null : marker(frame, /\[\[work (\w+)\]\]/);
  const sendOrder = marker(frame, /\[\[send ([^\]]+)\]\]/);
  const askOrder = marker(frame, /\[\[ask ([^\]]+)\]\]/);
  const checkpoints = `${asking(frame.threadId)}-steps`;
  const stepping = frame.prompt.startsWith('[Grimoire inbox') && existsSync(checkpoints);
  if (stepping || childWork?.[1] === 'steps') {
    // Ten steps, a turn each, with a question to the person between them.
    const has = name => hands.list().some(server => server.tools.includes(name));
    const kept = stepping ? JSON.parse(readFileSync(checkpoints, 'utf8')) : { step: 0, taskId: null };
    if (!stepping && has('list_tasks')) {
      const listed = await hands.call('list_tasks', {});
      kept.taskId = listed?.content?.[0]?.text?.match(/task-[\w-]+/)?.[0] ?? null;
    }
    kept.step += 1;
    writeFileSync(checkpoints, JSON.stringify(kept));
    const report = (state, text) => kept.taskId && has('report_task')
      ? hands.call('report_task', { taskId: kept.taskId, state, text }) : null;
    await report('TASK_STATE_WORKING', `step ${kept.step} done`);
    if (kept.step < 10) {
      await hands.call('ask_human', { question: `Step ${kept.step} of ${frame.threadId} done. Continue?`,
        options: [{ id: 'go', label: 'Continue' }, { id: 'stop', label: 'Stop' }] });
      say(`Step ${kept.step} done.`);
    } else {
      await report('TASK_STATE_COMPLETED', 'DONE after ten steps');
      say('DONE after ten steps.');
    }
  } else if (frame.prompt.includes('[Grimoire inbox') && existsSync(asking(frame.threadId))) {
    // The answer to the question below: the task ends in this turn, which the plugin runs.
    const listed = await hands.call('list_tasks', {});
    const taskId = listed?.content?.[0]?.text?.match(/task-[\w-]+/)?.[0] ?? readFileSync(asking(frame.threadId), 'utf8');
    // No report of being at work again: Core does that when the answer's turn begins.
    // `colourheld` keeps that turn open, long enough to close its chat or stop it.
    if (existsSync(`${asking(frame.threadId)}-held`)) await sleep(20_000);
    await hands.call('report_task', { taskId, state: 'TASK_STATE_COMPLETED', text: 'done with the answer' });
    say('Finished with your answer.');
  } else if (childWork?.[1].startsWith('colour')) {
    // Approval, then a question to the person and a report that the task waits for it.
    const listed = await hands.call('list_tasks', {});
    const taskId = listed?.content?.[0]?.text?.match(/task-[\w-]+/)?.[0];
    if (childWork[1] === 'colourlate') await sleep(12_000);
    if (childWork[1] === 'colourheld') writeFileSync(`${asking(frame.threadId)}-held`, '');
    const decision = await approval('echo alpha > approve.txt');
    say(`Approval: ${decision.allow ? 'allowed' : 'denied'}. `);
    writeFileSync(asking(frame.threadId), taskId ?? '');
    await hands.call('ask_human', { question: `Which colour for ${childWork[1]}?`, options: [{ id: 'blue', label: 'Blue' }, { id: 'green', label: 'Green' }] });
    await hands.call('report_task', { taskId, state: 'TASK_STATE_INPUT_REQUIRED', text: 'which colour?' });
    say('Waiting for the colour.');
  } else if (spawnOrder) {
    say('Starting. ');
    for (const order of spawnOrder[1].split(';')) {
      const [title, work] = order.split('|');
      const result = await hands.call('start_thread', { role: 'Roles/Developer.md', title, message: `[[work ${work}]] Please do the work named ${title}.` });
      say(`${title}: ${result?.content?.[0]?.text ?? ''} `);
    }
  } else if (childWork?.[1] === 'auth') {
    const listed = await hands.call('list_tasks', {});
    const taskId = listed?.content?.[0]?.text?.match(/task-[\w-]+/)?.[0];
    await hands.call('report_task', { taskId, state: 'TASK_STATE_AUTH_REQUIRED', text: 'May I use the staging account?' });
    say('Waiting for permission.');
  } else if (childWork) {
    const listed = await hands.call('list_tasks', {});
    const taskId = listed?.content?.[0]?.text?.match(/task-[\w-]+/)?.[0];
    for (let step = 1; step <= 10; step += 1) {
      say(`Step ${step} of 10. `);
      if (taskId) await hands.call('report_task', { taskId, state: 'TASK_STATE_WORKING', text: `progress ${step}` });
      await sleep(childWork[1] === 'slow' ? 2500 : 700);
    }
    say(`CHILD DONE (${childWork[1]}).`);
  } else if (sendOrder) {
    const [title, work] = sendOrder[1].split('|');
    const result = await hands.call('send_to_thread', { thread: title, message: `[[work ${work}]] One more thing for ${title}.` });
    say(`Sent: ${result?.content?.[0]?.text ?? ''}`);
  } else if (askOrder) {
    const result = await hands.call('ask_human', { question: askOrder[1], options: [{ id: 'yes', label: 'Yes' }, { id: 'no', label: 'No' }] });
    say(`Asked. ${result?.content?.[0]?.text ?? ''}`);
  } else {
    say(`Acknowledged turn on this thread.`);
  }
  hands.end();
  send({ type: 'turn_complete', sessionId: frame.resumeSessionId ?? session, liveTasks: [] });
}

createInterface({ input: process.stdin }).on('line', line => {
  const frame = JSON.parse(line);
  if (frame.type === 'tool_decision') { decisions.get(frame.requestId)?.(frame); decisions.delete(frame.requestId); }
  else if (frame.type === 'turn') void turn(frame).catch(error => { log({ event: 'error', error: String(error?.stack ?? error) }); send({ type: 'worker_error', code: 'worker_crashed', message: String(error) }); });
  else if (frame.type === 'close') process.exit(0);
}).on('close', () => process.exit(0));
