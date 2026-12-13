import { readFileSync, realpathSync } from 'node:fs';
import path from 'node:path';
import { createInterface } from 'node:readline';

import { query } from '@anthropic-ai/claude-agent-sdk';

const lines = createInterface({ input: process.stdin });
const input = lines[Symbol.asyncIterator]();
const send = frame => process.stdout.write(`${JSON.stringify(frame)}\n`);
const read = async () => JSON.parse((await input.next()).value);

const READ_ONLY_TOOLS = ['Read', 'Glob', 'Grep'];
const SDK_MODES = { read_only: 'default', workspace_write: 'acceptEdits', approval_required: 'default', full_access: 'default' };

// Core answers one request at a time, so concurrent tool checks wait their turn.
let turn = Promise.resolve();
let requests = 0;
function askCore(frame) {
  const reply = turn.then(async () => {
    const requestId = `claude-${++requests}`;
    send({ ...frame, requestId });
    const decision = await read();
    if (decision.type !== 'tool_decision' || decision.requestId !== requestId) throw new Error();
    return decision;
  });
  turn = reply.catch(() => {});
  return reply;
}

async function decide(permissionMode, toolName, toolInput) {
  if (toolName === 'AskUserQuestion') {
    const decision = await askCore({
      type: 'ask_user',
      questions: toolInput.questions.map(item => ({
        question: item.question,
        options: item.options.map(option => option.label),
      })),
    });
    return { behavior: 'allow', updatedInput: { ...toolInput, answers: decision.answers } };
  }
  // Every other tool runs unasked here; questions above still reach the person.
  if (permissionMode === 'full_access') return { behavior: 'allow', updatedInput: toolInput };
  // Grimoire's own tools only talk to the person and the plugin, which asks for itself.
  if (toolName.startsWith('mcp__grimoire__')) return { behavior: 'allow', updatedInput: toolInput };
  if (permissionMode !== 'read_only') {
    const decision = await askCore({ type: 'can_use_tool', toolName, input: toolInput });
    if (decision.allow) return { behavior: 'allow', updatedInput: toolInput };
  }
  return { behavior: 'deny', message: 'The user did not allow this tool.' };
}

// The project's own instructions, without its settings: those can pre-approve tools past Core.
function projectInstructions(root) {
  const readInside = relative => {
    try {
      const file = realpathSync(path.resolve(root, relative));
      const offset = path.relative(realpathSync(root), file);
      if (offset.startsWith('..') || path.isAbsolute(offset)) return '';
      return readFileSync(file, 'utf8').slice(0, 100_000);
    } catch {
      return '';
    }
  };
  return readInside('CLAUDE.md').replace(/^@(\S+)[ \t]*\r?$/gm, (line, file) => readInside(file) || line);
}

async function run() {
  const init = await read();
  if (init.type !== 'init' || !Object.hasOwn(SDK_MODES, init.permissionMode)) throw new Error();
  send({ type: 'ready' });
  const request = await read();
  if (request.type !== 'query' || typeof request.prompt !== 'string') throw new Error();

  let streamed = false;
  for await (const message of query({
    prompt: request.prompt,
    options: {
      cwd: process.cwd(),
      pathToClaudeCodeExecutable: process.argv[2],
      resume: init.resumeSessionId ?? undefined,
      model: request.model ?? undefined,
      includePartialMessages: true,
      settingSources: [],
      systemPrompt: { type: 'preset', preset: 'claude_code', append: projectInstructions(process.cwd()) },
      tools: init.permissionMode === 'read_only'
        ? [...READ_ONLY_TOOLS, 'AskUserQuestion']
        : { type: 'preset', preset: 'claude_code' },
      mcpServers: request.mcpServers ?? {},
      strictMcpConfig: true,
      permissionMode: SDK_MODES[init.permissionMode],
      canUseTool: (toolName, toolInput) => decide(init.permissionMode, toolName, toolInput),
    },
  })) {
    if (message.type === 'system' && message.subtype === 'init') {
      send({ type: 'session_bound', sessionId: message.session_id });
    } else if (message.type === 'stream_event' && message.event.type === 'content_block_delta'
        && message.event.delta.type === 'text_delta') {
      streamed = true;
      send({ type: 'stream_delta', text: message.event.delta.text });
    } else if (message.type === 'result') {
      if (message.subtype !== 'success' || message.is_error) throw new Error();
      if (!streamed && message.result) send({ type: 'stream_delta', text: message.result });
      send({ type: 'query_complete', sessionId: message.session_id });
      return;
    }
  }
  throw new Error();
}

try {
  await run();
} catch {
  send({ type: 'worker_error', code: 'worker_crashed', message: 'Claude SDK query failed.' });
  process.exitCode = 1;
} finally {
  lines.close();
}
