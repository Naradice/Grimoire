import { spawn } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';

const WORKER = path.resolve(__dirname, '../../../scripts/next-dev-claude-worker.mjs');
const dataUrl = (source: string): string => `data:text/javascript,${encodeURIComponent(source)}`;

// Stands in for Claude Code. The prompt says what a turn does; a message sent with
// shouldQuery false is answered with the empty result the CLI gives it.
const FAKE_SDK = dataUrl(`
  export function query({ prompt, options }) {
    const out = [];
    const notes = [];
    const modes = [options.permissionMode];
    let wake;
    let done = false;
    let release;
    const emit = message => { out.push(message); wake?.(); };
    const text = (value, extra) => emit({ type: 'stream_event', ...extra,
      event: { type: 'content_block_delta', delta: { type: 'text_delta', text: value } } });
    const result = extra => emit({ type: 'result', subtype: 'success', session_id: 's', ...extra });
    const level = (...ids) => emit({ type: 'system', subtype: 'background_tasks_changed',
      tasks: ids.map(id => ({ task_id: id })) });
    (async () => {
      let spent = 0;
      for await (const message of prompt) {
        const said = message.message.content;
        if (message.shouldQuery === false) { notes.push(said); result({ result: '' }); continue; }
        const mine = { user_message_uuid: message.uuid };
        if (Array.isArray(said)) {
          text(JSON.stringify(said.map(block => block.type === 'image'
            ? { image: block.source.media_type, base64: block.source.data } : block)), mine);
        } else if (said === 'options') {
          text(JSON.stringify({ settings: options.settings, dirs: options.additionalDirectories, extraArgs: options.extraArgs, disallowed: options.disallowedTools }), mine);
        } else if (said === 'mcp') {
          text(JSON.stringify({ servers: options.mcpServers, strict: options.strictMcpConfig }), mine);
        } else if (said === 'sources') {
          text(JSON.stringify({ sources: options.settingSources, strict: options.strictMcpConfig, append: options.systemPrompt.append, tools: options.tools }), mine);
        } else if (said === 'verdict') {
          text(JSON.stringify(await options.canUseTool('Bash', { command: 'echo hi' })), mine);
        } else if (said === 'tool') {
          const verdict = await options.canUseTool('Bash', { command: 'echo hi' });
          text(verdict.behavior, mine);
        } else if (said === 'plan') {
          const verdict = await options.canUseTool('ExitPlanMode', { plan: '# Plan\\n1. Do it', planFilePath: 'p.md' });
          text(JSON.stringify(verdict), mine);
        } else if (said === 'modes') {
          text(JSON.stringify(modes), mine);
        } else if (said === 'narrated') {
          text('Reading.', mine);
          emit({ type: 'stream_event', ...mine,
            event: { type: 'content_block_start', content_block: { type: 'tool_use' } } });
          text('Done', mine);
          text('.', mine);
        } else if (said === 'task') {
          level('t1');
          text('started', mine);
          result(mine);
          setTimeout(() => {
            level();
            emit({ type: 'system', subtype: 'task_notification', task_id: 't1', status: 'completed' });
            text('finished');
            result({ origin: { kind: 'task-notification' } });
          }, 100);
          continue;
        } else if (said === 'wakeup') {
          // Claude schedules a wakeup and ends the turn; the wakeup then begins a turn of its own.
          emit({ type: 'assistant', parent_tool_use_id: null, message: { content: [
            { type: 'tool_use', id: 'sw1', name: 'ScheduleWakeup', input: { delaySeconds: 0.2 } }] } });
          text('Scheduled.', mine);
          result(mine);
          setTimeout(() => {
            text('woke');
            result({ origin: { kind: 'task-notification' } });
          }, 300);
          continue;
        } else if (said === 'slow') {
          text('working', mine);
          await new Promise(resolve => { release = resolve; });
          emit({ type: 'result', subtype: 'error_during_execution', is_error: true, session_id: 's', ...mine });
          continue;
        } else if (said === 'rate') {
          emit({ type: 'rate_limit_event', session_id: 's',
            rate_limit_info: { rateLimitType: 'five_hour', utilization: 0.9 } });
          text('ok', mine);
        } else if (said === 'usage') {
          // The text streams first, as in Claude Code, and each call's message follows.
          text('ok', mine);
          // Two calls inside one turn: the context is as large as the largest prompt.
          for (const [input, created, read] of [[3, 100, 900], [5, 0, 1200]]) {
            emit({ type: 'assistant', ...mine, parent_tool_use_id: null,
              message: { usage: { input_tokens: input, cache_creation_input_tokens: created,
                cache_read_input_tokens: read, output_tokens: 7 } } });
          }
          emit({ type: 'assistant', parent_tool_use_id: 'sub-1',
            message: { usage: { input_tokens: 9000, output_tokens: 1 } } });
          result({ ...mine, modelUsage: { 'claude-opus': { contextWindow: 1000000 } } });
          continue;
        } else if (said === 'spent') {
          // The totals are of the whole query, so they grow from one result to the next.
          spent += 1;
          text('ok', mine);
          result({ ...mine, total_cost_usd: 0.25 * spent,
            usage: { input_tokens: 2, output_tokens: 3, cache_creation_input_tokens: 4, cache_read_input_tokens: 5 },
            modelUsage: { 'claude-opus': { inputTokens: 10 * spent, outputTokens: 20 * spent,
              cacheCreationInputTokens: 30 * spent, cacheReadInputTokens: 40 * spent, contextWindow: 1000000 } } });
          continue;
        } else if (said === 'activity') {
          // Shapes as the SDK emits them: one block per message, results on user messages.
          text('Looking.', mine);
          emit({ type: 'assistant', parent_tool_use_id: null, message: { content: [
            { type: 'thinking', thinking: 'plan it', signature: 'x' }] } });
          emit({ type: 'assistant', parent_tool_use_id: null, message: { content: [
            { type: 'tool_use', id: 'tu1', name: 'Edit', input: { file_path: 'a.md', new_string: 'y'.repeat(9000) } }] } });
          emit({ type: 'assistant', parent_tool_use_id: null, message: { content: [
            { type: 'tool_use', id: 'tu1', name: 'Edit', input: {} }] } });
          emit({ type: 'user', parent_tool_use_id: null,
            message: { content: [{ type: 'tool_result', tool_use_id: 'tu1', content: [{ type: 'text', text: 'edited' }] }] },
            tool_use_result: { filePath: 'a.md', originalFile: 'whole file', structuredPatch: [{ oldStart: 1, lines: ['-x', '+y'] }] } });
          emit({ type: 'assistant', parent_tool_use_id: 'sub-1', message: { content: [
            { type: 'thinking', thinking: 'not shown' },
            { type: 'tool_use', id: 'tu2', name: 'Read', input: { file_path: 'b.md' } },
            { type: 'text', text: 'said by a subagent' }] } });
          emit({ type: 'user', parent_tool_use_id: 'sub-1',
            message: { content: [{ type: 'tool_result', tool_use_id: 'tu2', content: 'nope', is_error: true }] },
            tool_use_result: 'Error: nope' });
          emit({ type: 'assistant', parent_tool_use_id: null, message: { content: [
            { type: 'tool_use', id: 'tu3', name: 'TodoWrite', input: { todos: [{ content: 'a', status: 'pending', activeForm: 'a' }] } }] } });
        } else if (said === '/compact') {
          // Claude names no request on a compaction: a boundary, then an empty result.
          emit({ type: 'system', subtype: 'compact_boundary', session_id: 's' });
          result({ result: '' });
          continue;
        } else if (said === 'limit') {
          result({ ...mine, is_error: true, result: "You've hit your 5-hour limit" });
          continue;
        } else if (said === 'broken') {
          result({ ...mine, subtype: 'error_during_execution', is_error: true,
            errors: ['API Error: overloaded', 'x'.repeat(900)] });
          continue;
        } else {
          text('notes: ' + notes.join('|'), mine);
        }
        result(mine);
      }
      done = true;
      wake?.();
    })();
    return {
      async interrupt() { release(); },
      async setPermissionMode(mode) { modes.push(mode); },
      async stopTask() {},
      async *[Symbol.asyncIterator]() {
        for (;;) {
          while (out.length) yield out.shift();
          if (done) return;
          await new Promise(resolve => { wake = resolve; });
        }
      },
    };
  }
`);
const HOOKS = dataUrl(`
  export async function resolve(specifier, context, next) {
    if (specifier === '@anthropic-ai/claude-agent-sdk') {
      return { url: ${JSON.stringify(FAKE_SDK)}, shortCircuit: true };
    }
    return next(specifier, context);
  }
`);
const REGISTER = dataUrl(`import { register } from 'node:module'; register(${JSON.stringify(HOOKS)});`);

type Frame = Record<string, unknown>;

const children = new Set<ReturnType<typeof spawn>>();

function startWorker(extra: Record<string, string> = {}, cwd?: string) {
  const child = spawn(process.execPath, ['--import', REGISTER, WORKER, 'claude'], {
    cwd, stdio: 'pipe', env: { ...process.env, GRIMOIRE_CLAUDE_WAKEUP_MIN_S: '0.2', ...extra },
  });
  children.add(child);
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  const send = (frame: Frame) => child.stdin.write(`${JSON.stringify(frame)}\n`);
  const next = async (): Promise<Frame> => JSON.parse((await lines.next()).value as string);
  /** Frames up to and including the first of the given type. */
  const until = async (type: string): Promise<Frame[]> => {
    const frames: Frame[] = [];
    do frames.push(await next()); while (frames[frames.length - 1].type !== type);
    return frames;
  };
  const turn = (turnId: string, prompt: string, permissionMode = 'full_access') =>
    send({ type: 'turn', turnId, prompt, permissionMode });
  const close = () => new Promise(resolve => {
    child.once('exit', resolve);
    send({ type: 'close' });
  });
  return { send, turn, until, close };
}

const types = (frames: Frame[]) => frames.map(frame => frame.type);
const said = (frames: Frame[]) => frames.filter(frame => frame.type === 'delta').map(frame => frame.text);

describe('next dev Claude worker', () => {
  jest.setTimeout(20_000);
  // A failed expectation skips close(), and a live worker would keep Jest from ending.
  afterEach(() => {
    for (const child of children) child.kill();
    children.clear();
  });

  describe('plan mode', () => {
    const planAsked = async (worker: ReturnType<typeof startWorker>) => {
      worker.turn('r1', 'plan', 'plan');
      const frames = await worker.until('ask_plan');
      return frames[frames.length - 1];
    };

    it('starts Claude in plan mode and puts the plan to Core when Claude is done planning', async () => {
      const worker = startWorker();
      const ask = await planAsked(worker);
      expect(ask).toMatchObject({ type: 'ask_plan', plan: '# Plan\n1. Do it', planFilePath: 'p.md' });
      worker.send({ type: 'tool_decision', requestId: ask.requestId, allow: true, mode: 'workspace_write' });
      const frames = await worker.until('turn_complete');
      expect(JSON.parse(said(frames).join(''))).toMatchObject({
        behavior: 'allow',
        updatedPermissions: [{ type: 'setMode', mode: 'acceptEdits', destination: 'session' }],
      });
      // Claude moved itself to acceptEdits through the approval; a turn asking for the same mode changes nothing.
      worker.turn('r2', 'modes', 'workspace_write');
      expect(JSON.parse(said(await worker.until('turn_complete')).join(''))).toEqual(['plan']);
      await worker.close();
    });

    it('sends the plan back with the words it was refused with, and keeps planning', async () => {
      const worker = startWorker();
      const ask = await planAsked(worker);
      worker.send({ type: 'tool_decision', requestId: ask.requestId, allow: false, feedback: 'Also cover tests' });
      const verdict = JSON.parse(said(await worker.until('turn_complete')).join(''));
      expect(verdict).toMatchObject({ behavior: 'deny', message: 'Also cover tests' });
      expect(verdict.interrupt).not.toBe(true);
      await worker.close();
    });

    it('stops the turn when the plan is neither approved nor answered', async () => {
      const worker = startWorker();
      const ask = await planAsked(worker);
      worker.send({ type: 'tool_decision', requestId: ask.requestId, allow: false });
      expect(JSON.parse(said(await worker.until('turn_complete')).join(''))).toMatchObject({ behavior: 'deny', interrupt: true });
      await worker.close();
    });

    it('moves a running session into plan mode when a later turn asks for it', async () => {
      const worker = startWorker();
      worker.turn('r1', 'hello', 'approval_required');
      await worker.until('turn_complete');
      worker.turn('r2', 'modes', 'plan');
      expect(JSON.parse(said(await worker.until('turn_complete')).join(''))).toEqual(['default', 'plan']);
      await worker.close();
    });
  });

  describe('a work place outside the vault', () => {
    let place = '';
    beforeAll(() => {
      place = mkdtempSync(path.join(tmpdir(), 'grimoire-place-'));
      writeFileSync(path.join(place, 'CLAUDE.md'), 'PLACE-RULES\n@docs/more.md\n');
      mkdirSync(path.join(place, 'docs'));
      writeFileSync(path.join(place, 'docs', 'more.md'), 'MORE');
      // What would turn Chrome on, were the folder the vault.
      mkdirSync(path.join(place, '.grimoire'));
      writeFileSync(path.join(place, '.grimoire', 'grimoire-settings.json'),
        JSON.stringify({ providerConfigs: { claude: { enableChrome: true } } }));
    });
    afterAll(() => rmSync(place, { recursive: true, force: true }));

    const asked = async (prompt: string, projectSettings: boolean, mode: string, own: boolean) => {
      const worker = startWorker({ GRIMOIRE_CLAUDE_USER_SETTINGS: own ? '1' : '0' }, place);
      worker.send({ type: 'turn', turnId: 'r1', prompt, permissionMode: mode, place: { projectSettings } });
      const answer = JSON.parse(said(await worker.until('turn_complete')).join(''));
      await worker.close();
      return answer;
    };

    it('says that it applies the settings of places', async () => {
      const worker = startWorker();
      worker.send({ type: 'declare' });
      expect(await worker.until('declared')).toEqual([{ type: 'declared', places: 1 }]);
      await worker.close();
    });

    it('loads no setting of the folder unless the place is trusted, and gives its instructions as text', async () => {
      for (const own of [true, false]) {
        const untrusted = await asked('sources', false, 'workspace_write', own);
        expect(untrusted.sources).toEqual(own ? ['user'] : []);
        expect(untrusted.append).toBe('PLACE-RULES\nMORE\n');
        const trusted = await asked('sources', true, 'workspace_write', own);
        expect(trusted.sources).toEqual(own ? ['user', 'project', 'local'] : ['project', 'local']);
        expect(trusted.append).toBeUndefined();
      }
    });

    it('loads no setting source at all for a run that only reads or plans', async () => {
      for (const mode of ['read_only', 'plan']) {
        const answer = await asked('sources', true, mode, true);
        expect(answer.sources).toEqual([]);
        expect(answer.append).toBe('PLACE-RULES\nMORE\n');
      }
    });

    it('offers only the servers Core passes, and nothing a file in the folder turns on', async () => {
      for (const trusted of [false, true]) {
        expect((await asked('mcp', trusted, 'full_access', true)).strict).toBe(true);
        const options = await asked('options', trusted, 'full_access', true);
        expect(options.extraArgs).toBeUndefined();
        expect(options.settings).toBeUndefined();
      }
    });
  });

  it('tells Claude why Core refused a tool that nobody was asked about', async () => {
    const worker = startWorker();
    worker.turn('r1', 'verdict', 'workspace_write');
    const frames = await worker.until('can_use_tool');
    worker.send({ type: 'tool_decision', requestId: frames[frames.length - 1].requestId, allow: false, message: 'No one is here.' });
    expect(JSON.parse(said(await worker.until('turn_complete')).join(''))).toEqual({ behavior: 'deny', message: 'No one is here.' });
    await worker.close();
  });

  it('breaks the prose where Claude used a tool', async () => {
    const worker = startWorker();
    worker.turn('r1', 'narrated');
    expect(said(await worker.until('turn_complete')).join('')).toBe('Reading.\n\n\u001e\n\nDone.');
    await worker.close();
  });

  it('reports how full the context is, from the main agent only', async () => {
    const worker = startWorker();
    worker.turn('r1', 'usage');
    const frames = await worker.until('turn_complete');
    const usage = frames.filter(frame => frame.type === 'context_usage').map(frame => frame.usage);
    expect(usage.at(-1)).toEqual({
      inputTokens: 5, cacheCreationInputTokens: 100, cacheReadInputTokens: 1200,
      contextTokens: 1305, contextWindow: 1000000,
    });
    expect(usage.every(item => (item as { contextTokens: number }).contextTokens < 9000)).toBe(true);
    await worker.close();
  });

  it('reports what each turn used, from the running totals of the query', async () => {
    const worker = startWorker();
    worker.turn('r1', 'spent');
    const first = (await worker.until('turn_complete')).at(-1) as Record<string, any>;
    const each = { inputTokens: 10, outputTokens: 20, cacheWriteTokens: 30, cacheReadTokens: 40, costUsd: 0.25 };
    expect(first.usage).toEqual(each);
    worker.turn('r2', 'spent');
    const second = (await worker.until('turn_complete')).at(-1) as Record<string, any>;
    expect(second.usage).toEqual(each);
    await worker.close();
  });

  it('reports what Claude did besides speaking, bounded and without its words', async () => {
    const worker = startWorker();
    worker.turn('r1', 'activity');
    const frames = await worker.until('turn_complete');
    const events = frames.filter(frame => frame.type === 'activity').map(frame => frame.event as Record<string, any>);
    expect(said(frames)).toEqual(['Looking.']);
    expect(events.map(event => [event.kind, event.id ?? null, event.subagentId ?? null])).toEqual([
      ['thinking', null, null],
      ['tool_use', 'tu1', null],
      ['tool_result', 'tu1', null],
      ['tool_use', 'tu2', 'sub-1'],
      ['tool_result', 'tu2', 'sub-1'],
      ['tool_use', 'tu3', null],
    ]);
    // A long input is cut rather than kept, and a call seen twice is told once.
    expect(events[1].input.new_string.length).toBeLessThan(4100);
    expect(events[2]).toMatchObject({ content: 'edited', isError: false });
    expect(events[2].toolUseResult).toEqual({ filePath: 'a.md', structuredPatch: [{ oldStart: 1, lines: ['-x', '+y'] }] });
    expect(events[4]).toMatchObject({ content: 'nope', isError: true });
    expect(events[4].toolUseResult).toBeUndefined();
    expect(events[5].input.todos[0].content).toBe('a');
    await worker.close();
  });

  it('ends a compaction turn that streamed nothing and names no request', async () => {
    const worker = startWorker();
    worker.turn('r1', '/compact');
    const frames = await worker.until('turn_complete');
    expect(said(frames)).toEqual([]);
    expect(frames.at(-1)).toMatchObject({ type: 'turn_complete', sessionId: 's' });
    await worker.close();
  });

  it('starts Claude with the vault rules and folders of a project turn', async () => {
    const worker = startWorker();
    const permissionRules = { deny: ['Read(//v/secret.md)'], ask: ['Bash(git push:*)'] };
    worker.send({
      type: 'turn', turnId: 'r1', prompt: 'options', permissionMode: 'workspace_write',
      vaultRoot: 'C:/v', additionalDirectories: ['C:/v/policy'], permissionRules,
    });
    expect(JSON.parse(said(await worker.until('turn_complete'))[0] as string)).toEqual({
      settings: { permissions: permissionRules }, dirs: ['C:/v/policy'],
    });
    await worker.close();
  });

  it('hands remote MCP servers to Claude as Core described them', async () => {
    const worker = startWorker();
    const mcpServers = {
      local: { type: 'stdio', command: 'node', args: ['a.js'], env: {} },
      docs: { type: 'http', url: 'http://127.0.0.1:9/mcp', headers: { Authorization: 'Bearer t' } },
      feed: { type: 'sse', url: 'https://example.test/sse', headers: {} },
    };
    worker.send({ type: 'turn', turnId: 'r1', prompt: 'mcp', permissionMode: 'workspace_write', mcpServers });
    expect(JSON.parse(said(await worker.until('turn_complete'))[0] as string).servers).toEqual(mcpServers);
    await worker.close();
  });

  it('puts the images of a turn ahead of its words, read from the files Core named', async () => {
    const folder = mkdtempSync(path.join(tmpdir(), 'grimoire-images-'));
    const file = path.join(folder, 'a.png');
    writeFileSync(file, Buffer.from([1, 2, 3]));
    const worker = startWorker();
    worker.send({
      type: 'turn', turnId: 'r1', prompt: 'look', permissionMode: 'full_access',
      images: [{ path: file, mediaType: 'image/png' }],
    });
    expect(JSON.parse(said(await worker.until('turn_complete'))[0] as string)).toEqual([
      { image: 'image/png', base64: 'AQID' },
      { type: 'text', text: 'look' },
    ]);
    await worker.close();
    rmSync(folder, { recursive: true, force: true });
  });

  it('fails the turn, naming no path, when an image cannot be read', async () => {
    const worker = startWorker();
    worker.send({
      type: 'turn', turnId: 'r1', prompt: 'look', permissionMode: 'full_access',
      images: [{ path: path.join(tmpdir(), 'grimoire-no-such-secret-dir', 'x.png'), mediaType: 'image/png' }],
    });
    const frame = (await worker.until('worker_error')).pop() as Frame;
    expect(frame.message).toBe('An image of this turn could not be read.');
    expect(String(frame.message)).not.toContain('secret');
  });

  describe("the vault's commands, skills and agents", () => {
    const sourcesOf = async (permissionMode: string, extra: Record<string, string> = {}) => {
      const worker = startWorker(extra);
      worker.send({ type: 'turn', turnId: 'r1', prompt: 'sources', permissionMode });
      const reported = JSON.parse(said(await worker.until('turn_complete'))[0] as string);
      await worker.close();
      return reported;
    };

    it('loads only the project source, so Claude expands them and no user setting answers for Core', async () => {
      for (const mode of ['read_only', 'approval_required', 'workspace_write', 'full_access']) {
        const reported = await sourcesOf(mode);
        expect(reported.sources).toEqual(['project']);
        // The MCP servers are still only the ones Core hands over.
        expect(reported.strict).toBe(true);
      }
    });

    it('keeps read-only to the tools it is limited to', async () => {
      expect((await sourcesOf('read_only')).tools).toEqual(['Read', 'Glob', 'Grep', 'AskUserQuestion']);
    });

    it('can be switched off', async () => {
      expect((await sourcesOf('full_access', { GRIMOIRE_CLAUDE_PROJECT_SETTINGS: '0' })).sources).toEqual([]);
    });

    it('does not add the instructions Claude reads itself', async () => {
      expect((await sourcesOf('full_access')).append).toBe('');
    });
  });

  it('tells Claude when to compact by itself, within the window it accepts', async () => {
    const ask = async (autoCompactTokens: number) => {
      const worker = startWorker();
      worker.send({ type: 'turn', turnId: 'r1', prompt: 'options', permissionMode: 'workspace_write', autoCompactTokens });
      const reported = JSON.parse(said(await worker.until('turn_complete'))[0] as string);
      await worker.close();
      return reported.settings;
    };
    expect(await ask(400_000)).toEqual({ autoCompactWindow: 400_000 });
    expect(await ask(20_000)).toEqual({ autoCompactWindow: 100_000 });
    expect(await ask(5_000_000)).toEqual({ autoCompactWindow: 1_000_000 });
  });

  it('runs tools without asking Core only under full access', async () => {
    const unasked = startWorker();
    unasked.turn('r1', 'tool');
    expect(said(await unasked.until('turn_complete'))).toEqual(['allow']);
    await unasked.close();

    const asked = startWorker();
    asked.turn('r1', 'tool', 'approval_required');
    const question = (await asked.until('can_use_tool')).pop() as Frame;
    asked.send({ type: 'tool_decision', requestId: question.requestId, allow: false });
    expect(said(await asked.until('turn_complete'))).toEqual(['deny']);
    await asked.close();
  });

  it('keeps a task listed until the turn Claude begins for it has answered', async () => {
    const worker = startWorker();
    worker.turn('r1', 'task');
    const first = await worker.until('turn_complete');
    expect(first[first.length - 1].liveTasks).toEqual(['t1']);

    const woken = await worker.until('turn_complete');
    expect(types(woken)).toEqual(['woken_started', 'delta', 'turn_complete']);
    expect(said(woken)).toEqual(['finished']);
    expect(woken[2].liveTasks).toEqual([]);
    await worker.close();
  });

  it('keeps the session alive while Claude has a wakeup scheduled', async () => {
    const worker = startWorker();
    worker.turn('r1', 'wakeup');
    const first = await worker.until('turn_complete');
    const live = first[first.length - 1].liveTasks as string[];
    expect(live).toHaveLength(1);
    expect(live[0]).toMatch(/^wakeup:/);

    const woken = await worker.until('turn_complete');
    expect(types(woken)).toEqual(['woken_started', 'delta', 'turn_complete']);
    expect(said(woken)).toEqual(['woke']);
    expect(woken[2].liveTasks).toEqual([]);
    await worker.close();
  });

  it.each([
    ['full_access', true, { chrome: null }],
    ['workspace_write', true, { chrome: null }],
    ['read_only', true, undefined],
    ['full_access', false, undefined],
  ])('in %s with the Chrome setting %s starts Claude with %j', async (permissionMode, enableChrome, extraArgs) => {
    const vaultRoot = mkdtempSync(path.join(tmpdir(), 'grimoire-vault-'));
    mkdirSync(path.join(vaultRoot, '.grimoire'));
    writeFileSync(
      path.join(vaultRoot, '.grimoire', 'grimoire-settings.json'),
      JSON.stringify({ providerConfigs: { claude: { enableChrome } } }),
    );
    const worker = startWorker();
    worker.send({ type: 'turn', turnId: 'r1', prompt: 'options', permissionMode, vaultRoot });
    expect(JSON.parse(said(await worker.until('turn_complete'))[0] as string).extraArgs).toEqual(extraArgs);
    await worker.close();
    rmSync(vaultRoot, { recursive: true, force: true });
  });

  it.each([
    ['full_access', true, true],
    ['full_access', false, false],
    ['read_only', true, false],
  ])('in %s with the Chrome setting %s, the empty-tab rule and block are present: %s', async (permissionMode, enableChrome, present) => {
    const vaultRoot = mkdtempSync(path.join(tmpdir(), 'grimoire-vault-'));
    mkdirSync(path.join(vaultRoot, '.grimoire'));
    writeFileSync(
      path.join(vaultRoot, '.grimoire', 'grimoire-settings.json'),
      JSON.stringify({ providerConfigs: { claude: { enableChrome } } }),
    );
    const worker = startWorker();
    worker.send({ type: 'turn', turnId: 'r1', prompt: 'options', permissionMode, vaultRoot });
    const options = JSON.parse(said(await worker.until('turn_complete'))[0] as string);
    expect(options.disallowed).toEqual(present ? ['mcp__claude-in-chrome__tabs_create_mcp'] : undefined);
    worker.send({ type: 'turn', turnId: 'r2', prompt: 'sources', permissionMode, vaultRoot });
    const sources = JSON.parse(said(await worker.until('turn_complete'))[0] as string);
    expect(String(sources.append ?? '').includes('never create or leave an empty tab')).toBe(present);
    await worker.close();
    rmSync(vaultRoot, { recursive: true, force: true });
  });

  it('keeps the empty-tab rule when the person\'s own settings are used', async () => {
    const vaultRoot = mkdtempSync(path.join(tmpdir(), 'grimoire-vault-'));
    mkdirSync(path.join(vaultRoot, '.grimoire'));
    writeFileSync(
      path.join(vaultRoot, '.grimoire', 'grimoire-settings.json'),
      JSON.stringify({ providerConfigs: { claude: { enableChrome: true } } }),
    );
    const worker = startWorker({ GRIMOIRE_CLAUDE_USER_SETTINGS: '1' });
    worker.send({ type: 'turn', turnId: 'r1', prompt: 'sources', permissionMode: 'full_access', vaultRoot });
    const sources = JSON.parse(said(await worker.until('turn_complete'))[0] as string);
    expect(sources.append).toContain('never create or leave an empty tab');
    await worker.close();
    rmSync(vaultRoot, { recursive: true, force: true });
  });

  it('passes the rate limit Claude reports on to Core', async () => {
    const worker = startWorker();
    worker.turn('r1', 'rate');
    const frames = await worker.until('turn_complete');
    expect(frames.find(frame => frame.type === 'rate_limit')).toEqual({
      type: 'rate_limit', key: 'five_hour', info: { rateLimitType: 'five_hour', utilization: 0.9 },
    });
    await worker.close();
  });

  it('reports the reason Claude gave for a failed turn, bounded', async () => {
    const limited = startWorker();
    limited.turn('r1', 'limit');
    expect((await limited.until('worker_error')).pop()).toMatchObject({
      code: 'worker_crashed', message: "You've hit your 5-hour limit",
    });

    const broken = startWorker();
    broken.turn('r1', 'broken');
    const message = (await broken.until('worker_error')).pop()?.message as string;
    expect(message.startsWith('API Error: overloaded x')).toBe(true);
    expect(message).toHaveLength(500);
  });

  it('tells Claude that a cancelled request is not to be carried out', async () => {
    const worker = startWorker();
    worker.turn('r1', 'slow');
    await worker.until('delta');
    worker.send({ type: 'interrupt', turnId: 'r1' });
    await worker.until('turn_complete');

    worker.turn('r2', 'what were you told');
    const next = await worker.until('turn_complete');
    expect(said(next)).toEqual(['notes: I cancelled my previous request. Do not carry it out, now or later.']);
    await worker.close();
  });
});
