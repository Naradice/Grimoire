// One Claude session for one Core provider session: it takes turns over stdin for as
// long as Core keeps it, and reports the turns Claude begins by itself when a
// background task ends. The frames are those of core/src/provider_session.rs.
import { randomUUID } from 'node:crypto';
import { readFileSync, realpathSync } from 'node:fs';
import path from 'node:path';
import { createInterface } from 'node:readline';

import { query } from '@anthropic-ai/claude-agent-sdk';

const send = frame => process.stdout.write(`${JSON.stringify(frame)}\n`);

const READ_ONLY_TOOLS = ['Read', 'Glob', 'Grep'];
const SDK_MODES = { plan: 'plan', read_only: 'default', workspace_write: 'acceptEdits', approval_required: 'default', full_access: 'default' };
// Put between what Claude says before a tool and after it. Core keeps a turn's prose as one
// string, and the plugin takes what follows the last of these as the reply.
const MESSAGE_BREAK = '\n\n\u001e\n\n';
const CANCELLED_NOTE = 'I cancelled my previous request. Do not carry it out, now or later.';
// How long an ended task waits for the turn that answers it before it is reported.
const ANSWER_GRACE_MS = Number(process.env.GRIMOIRE_CLAUDE_TASK_GRACE_MS) || 15_000;
// The runtime fires a wakeup a few seconds after its time (64-69s for a 60s request) and clamps the
// delay to [60, 3600], so a wakeup is given a longer grace than a task that has just ended.
const WAKEUP_GRACE_MS = Math.max(ANSWER_GRACE_MS, Number(process.env.GRIMOIRE_CLAUDE_WAKEUP_GRACE_MS) || 90_000);
const WAKEUP_MIN_S = Number(process.env.GRIMOIRE_CLAUDE_WAKEUP_MIN_S) || 60;

let sdk;
let sessionId;
let permissionMode;
/** Set for a run in a work place outside the vault: `{ projectSettings }`, as Core sends it. */
let place;
/** The person's turn Core is waiting for. */
let person;
/** The turn Claude is working on: the person's, or one it began itself. */
let current;
const finishedTurns = new Set();
/** Background tasks Core has not been told the end of. */
const tasks = new Map();

const inbox = [];
let wakeInput;
let inputClosed = false;
async function* userMessages() {
  for (;;) {
    while (inbox.length) yield inbox.shift();
    if (inputClosed) return;
    await new Promise(resolve => { wakeInput = resolve; });
  }
}
function toClaude(content, extra) {
  inbox.push({
    type: 'user', message: { role: 'user', content }, parent_tool_use_id: null,
    session_id: sessionId ?? '', ...extra,
  });
  wakeInput?.();
}

// Core answers one request at a time, so concurrent tool checks wait their turn.
let asking = Promise.resolve();
let requests = 0;
const decisions = new Map();
function askCore(frame) {
  const reply = asking.then(() => {
    // A question can come before the turn has streamed anything. Core only listens
    // for one while a turn is running.
    if (!current && person?.pushed) beginTurn(true);
    if (!current) return { allow: false, answers: {} };
    const requestId = `claude-${++requests}`;
    send({ ...frame, requestId });
    return new Promise(resolve => decisions.set(requestId, resolve));
  });
  asking = reply.catch(() => {});
  return reply;
}

// Claude is done planning. The plan is the person's to approve, and what they say comes back as
// the answer: the mode to carry on in, the words the plan was sent back with, or neither.
async function decidePlan(toolInput) {
  const decision = await askCore({
    type: 'ask_plan',
    plan: typeof toolInput.plan === 'string' ? toolInput.plan : '',
    ...(typeof toolInput.planFilePath === 'string' ? { planFilePath: toolInput.planFilePath } : {}),
  });
  if (decision.allow) {
    // Planning is over, so the mode must be one that can act; Core names it.
    const next = Object.hasOwn(SDK_MODES, decision.mode) && decision.mode !== 'plan' ? decision.mode : 'approval_required';
    permissionMode = next;
    return {
      behavior: 'allow', updatedInput: toolInput,
      updatedPermissions: [{ type: 'setMode', mode: SDK_MODES[next], destination: 'session' }],
    };
  }
  if (typeof decision.feedback === 'string' && decision.feedback.trim()) {
    return { behavior: 'deny', message: decision.feedback, interrupt: false };
  }
  return { behavior: 'deny', message: 'The user cancelled the plan.', interrupt: true };
}

async function decide(toolName, toolInput) {
  if (toolName === 'ExitPlanMode' && permissionMode === 'plan') return decidePlan(toolInput);
  if (toolName === 'AskUserQuestion') {
    const decision = await askCore({
      type: 'ask_user',
      questions: toolInput.questions.map(item => ({
        question: item.question,
        options: item.options.map(option => option.label),
      })),
    });
    if (decision.answers) return { behavior: 'allow', updatedInput: { ...toolInput, answers: decision.answers } };
    return { behavior: 'deny', message: decision.message ?? 'The user did not answer.' };
  }
  // Every other tool runs unasked here; questions above still reach the person.
  if (permissionMode === 'full_access') return { behavior: 'allow', updatedInput: toolInput };
  // Grimoire's own tools only talk to the person and the plugin, which asks for itself.
  if (/^mcp__grimoire(_tasks)?__/.test(toolName)) return { behavior: 'allow', updatedInput: toolInput };
  if (permissionMode !== 'read_only' && permissionMode !== 'plan') {
    const decision = await askCore({ type: 'can_use_tool', toolName, input: toolInput });
    if (decision.allow) return { behavior: 'allow', updatedInput: toolInput };
    // Core refuses on its own where nobody can be asked, and says why.
    if (decision.message) return { behavior: 'deny', message: decision.message };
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

// In a project folder, the vault's own instructions come before the folder's.
function instructionsFor(vaultRoot, folder) {
  const roots = vaultRoot && path.resolve(vaultRoot) !== path.resolve(folder) ? [vaultRoot, folder] : [folder];
  return roots.map(projectInstructions).filter(Boolean).join('\n\n');
}

// The vault's instructions when the turn runs in another folder; Claude reads the folder's own.
function vaultOnlyInstructions(vaultRoot, folder) {
  return vaultRoot && path.resolve(vaultRoot) !== path.resolve(folder) ? projectInstructions(vaultRoot) : '';
}

const liveTasks = () => [...tasks.keys()];

function reportEnded(id) {
  const task = tasks.get(id);
  if (!task) return;
  clearTimeout(task.timer);
  tasks.delete(id);
  send({ type: 'task_status', taskId: id, status: task.status ?? 'completed' });
}

// An ended task normally gets a turn that answers it. If none comes, report it anyway.
function awaitAnswers() {
  for (const [id, task] of tasks) {
    if (task.live || task.timer || current) continue;
    task.timer = setTimeout(() => reportEnded(id), task.wakeup ? WAKEUP_GRACE_MS : ANSWER_GRACE_MS);
  }
}

// Core records this as the run's error, so only Claude's own words go in it: a parse error
// would quote the frame, and with it the prompt.
function fail(reason, usage) {
  const said = typeof reason === 'string' ? reason.replace(/\s+/g, ' ').trim().slice(0, 500) : '';
  send({ type: 'worker_error', code: 'worker_crashed', message: said || 'Claude SDK query failed.', ...(usage ? { usage } : {}) });
  process.exit(1);
}

// What the person said, with the images of the turn ahead of the words as in a local chat. Core
// has checked each file; the bytes are read here because the SDK takes them inline.
function turnContent(turn) {
  if (!Array.isArray(turn.images) || !turn.images.length) return turn.prompt;
  const blocks = turn.images.map(image => {
    if (typeof image?.path !== 'string' || !/^image\/(png|jpeg|gif|webp)$/.test(image.mediaType)) {
      fail('A turn named an image Claude cannot take.');
    }
    let data;
    try {
      data = readFileSync(image.path).toString('base64');
    } catch {
      fail('An image of this turn could not be read.');
    }
    return { type: 'image', source: { type: 'base64', media_type: image.mediaType, data } };
  });
  if (turn.prompt.trim()) blocks.push({ type: 'text', text: turn.prompt });
  return blocks;
}

function stopTurn() {
  current.interrupted = true;
  void sdk.interrupt().then(
    // Without this a later turn can take up the request that was just cancelled.
    () => toClaude(CANCELLED_NOTE, { shouldQuery: false }),
    fail,
  );
}

function handOver() {
  if (!person || person.pushed || current) return;
  if (person.cancelled) return completePerson();
  person.pushed = true;
  toClaude(person.prompt, { uuid: person.uuid });
}

function completePerson(usage) {
  finishedTurns.add(person.turnId);
  person = undefined;
  send({ type: 'turn_complete', sessionId: sessionId ?? '', liveTasks: liveTasks(), ...(usage ? { usage } : {}) });
}

const answers = message => (message.user_message_uuids ?? [message.user_message_uuid]).includes(person?.uuid);

function beginTurn(mine) {
  for (const task of tasks.values()) {
    clearTimeout(task.timer);
    task.timer = undefined;
  }
  current = { woken: !mine, streamed: false, interrupted: false };
  if (!mine) {
    send({ type: 'woken_started' });
    return;
  }
  if (sessionId) send({ type: 'session_bound', sessionId });
  if (person.cancelled) stopTurn();
}

// What a person sees of the work is a picture of it, not a second transcript: strings,
// lists and depth are cut so one big file or command cannot fill a run's record.
const ACTIVITY_STRING = 4_000;
const ACTIVITY_LIST = 100;
const ACTIVITY_DEPTH = 8;
const ACTIVITY_EVENT = 16_000;
const ACTIVITY_THINKING = 8_000;

function trimmed(value, depth = 0) {
  if (typeof value === 'string') {
    return value.length > ACTIVITY_STRING ? `${value.slice(0, ACTIVITY_STRING)}…` : value;
  }
  if (!value || typeof value !== 'object') return value;
  if (depth >= ACTIVITY_DEPTH) return '…';
  if (Array.isArray(value)) return value.slice(0, ACTIVITY_LIST).map(item => trimmed(item, depth + 1));
  return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, trimmed(item, depth + 1)]));
}

// Within the cap, or nothing: half a JSON value is no value.
function withinEventCap(value) {
  const cut = trimmed(value);
  return JSON.stringify(cut ?? null).length <= ACTIVITY_EVENT ? cut : undefined;
}

function resultText(content) {
  if (typeof content === 'string') return content;
  if (!Array.isArray(content)) return '';
  return content
    .map(part => (typeof part === 'string' ? part : part?.type === 'text' ? part.text ?? '' : ''))
    .filter(Boolean)
    .join('\n');
}

const seenToolUses = new Set();

// The tool calls, results and thinking of a message, as Core keeps and shows them. The
// words themselves travel as deltas, so text blocks are not repeated here.
function reportActivity(message) {
  if (!current) return;
  const parent = message.parent_tool_use_id || undefined;
  const subagent = parent ? { subagentId: parent } : {};
  const blocks = Array.isArray(message.message?.content) ? message.message.content : [];
  for (const block of blocks) {
    if (!block || typeof block !== 'object') continue;
    let event;
    if (message.type === 'assistant' && block.type === 'thinking' && block.thinking && !parent) {
      event = { kind: 'thinking', content: String(block.thinking).slice(0, ACTIVITY_THINKING) };
    } else if (message.type === 'assistant' && block.type === 'tool_use' && block.id) {
      if (seenToolUses.has(block.id)) continue;
      seenToolUses.add(block.id);
      const input = block.input && typeof block.input === 'object' && !Array.isArray(block.input) ? block.input : {};
      event = {
        kind: 'tool_use', id: block.id, name: block.name || 'unknown',
        input: withinEventCap(input) ?? { truncated: true }, ...subagent,
      };
    } else if (message.type === 'user' && block.type === 'tool_result' && block.tool_use_id) {
      const { originalFile: _file, ...kept } = message.tool_use_result && typeof message.tool_use_result === 'object'
        ? message.tool_use_result : {};
      const toolUseResult = blocks.filter(item => item?.type === 'tool_result').length === 1
        ? withinEventCap(kept) : undefined;
      event = {
        kind: 'tool_result', id: block.tool_use_id,
        content: resultText(block.content).slice(0, ACTIVITY_THINKING),
        isError: block.is_error === true,
        ...(toolUseResult && Object.keys(toolUseResult).length ? { toolUseResult } : {}),
        ...subagent,
      };
    }
    if (event) send({ type: 'activity', event });
  }
}

function reportContext(contextWindow) {
  const held = current?.usage;
  if (!held) return;
  const contextTokens = held.inputTokens + held.cacheCreationInputTokens + held.cacheReadInputTokens;
  if (contextTokens <= 0) return;
  send({
    type: 'context_usage',
    usage: { ...held, contextTokens, ...(contextWindow ? { contextWindow } : {}) },
  });
}

// `modelUsage` and the cost are running totals of the query, so a turn used what they grew by.
// A resumed session can start from the totals of its earlier turns: its first turn takes the
// result's own `usage`, which is per turn but counts the main agent only, and names no cost.
let totals;
let resumed = false;

function turnUsage(result) {
  const models = Object.values(result.modelUsage ?? {});
  const sum = key => models.reduce((all, entry) => all + (Number(entry?.[key]) || 0), 0);
  const now = {
    inputTokens: sum('inputTokens'), outputTokens: sum('outputTokens'),
    cacheWriteTokens: sum('cacheCreationInputTokens'), cacheReadTokens: sum('cacheReadInputTokens'),
    costUsd: Number(result.total_cost_usd) || 0,
  };
  if (!Object.values(now).some(value => value > 0)) return undefined;
  const before = totals;
  totals = now;
  if (!before && resumed) {
    const own = result.usage;
    return own && {
      inputTokens: own.input_tokens ?? 0, outputTokens: own.output_tokens ?? 0,
      cacheWriteTokens: own.cache_creation_input_tokens ?? 0, cacheReadTokens: own.cache_read_input_tokens ?? 0,
      mainLoopOnly: true,
    };
  }
  // Totals that shrank were reset on the way (`/clear`): they are this turn's own.
  const reset = !before || Object.keys(now).some(key => now[key] < before[key]);
  const used = Object.fromEntries(Object.entries(now).map(([key, value]) => [key, reset ? value : value - before[key]]));
  if (result.total_cost_usd === undefined) delete used.costUsd;
  return used;
}

function endTurn(result) {
  const { woken, streamed, interrupted } = current;
  if (!interrupted && (result.subtype !== 'success' || result.is_error)) {
    fail(result.result || result.errors?.join(' '), turnUsage(result));
  }
  const usage = turnUsage(result);
  sessionId = result.session_id ?? sessionId;
  // Only the result knows the model's window; it is told once the turn's usage is final.
  const window = Object.values(result.modelUsage ?? {})
    .map(entry => entry?.contextWindow)
    .find(value => Number.isFinite(value) && value > 0);
  if (window) reportContext(window);
  if (!interrupted && !streamed && result.result) send({ type: 'delta', text: result.result });
  current = undefined;
  if (woken) {
    // This turn answered the tasks that had ended.
    for (const [id, task] of tasks) {
      if (task.live) continue;
      if (task.status && task.status !== 'completed') reportEnded(id);
      else tasks.delete(id);
    }
    send({ type: 'turn_complete', sessionId: sessionId ?? '', liveTasks: liveTasks(), ...(usage ? { usage } : {}) });
    // Claude can fold a waiting request into the turn it began itself.
    if (person?.pushed && answers(result)) completePerson();
  } else {
    completePerson(usage);
  }
  awaitAnswers();
  handOver();
}

function onMessage(message) {
  if (message.type === 'system' && message.subtype === 'init') {
    sessionId = message.session_id;
  } else if (message.type === 'rate_limit_event') {
    const info = message.rate_limit_info;
    if (info) send({ type: 'rate_limit', key: info.rateLimitType ?? 'unknown', info });
  } else if (message.type === 'system' && message.subtype === 'background_tasks_changed') {
    const live = new Set(message.tasks.filter(task => !task.ambient).map(task => task.task_id));
    for (const id of live) {
      if (!tasks.has(id)) tasks.set(id, { live: true });
    }
    // A wakeup is not in the SDK's list, so only the tasks it names change here.
    for (const [id, task] of tasks) if (!task.wakeup) task.live = live.has(id);
    awaitAnswers();
  } else if (message.type === 'system' && message.subtype === 'task_notification') {
    const task = tasks.get(message.task_id);
    if (task) task.status = message.status;
  } else if (message.type === 'assistant' || message.type === 'user') {
    reportActivity(message);
    if (message.type === 'assistant') {
      reportUsage(message);
      trackWakeups(message);
    }
  } else if (message.type === 'system' && message.subtype === 'compact_boundary') {
    // A compaction streams no text and its result names no request, so the boundary
    // is the only sign that the turn Claude is on is the person's.
    if (!current && person?.pushed) beginTurn(true);
  } else if (message.type === 'stream_event' && !message.parent_tool_use_id) {
    if (!current) {
      const stamped = message.user_message_uuid ?? message.user_message_uuids;
      const ended = [...tasks.values()].some(task => !task.live);
      beginTurn(Boolean(person?.pushed) && (stamped ? answers(message) : !ended));
    }
    if (message.event.type === 'content_block_start' && message.event.content_block?.type === 'tool_use') {
      current.usedTool = current.streamed;
    } else if (message.event.type === 'content_block_delta' && message.event.delta.type === 'text_delta') {
      if (current.usedTool) send({ type: 'delta', text: MESSAGE_BREAK });
      current.usedTool = false;
      current.streamed = true;
      send({ type: 'delta', text: message.event.delta.text });
    }
  } else if (message.type === 'result') {
    if (!current) {
      // A turn that streamed nothing. The cancellation note also ends in an empty
      // result, which belongs to no turn.
      const woken = message.origin?.kind === 'task-notification';
      const mine = !woken && person?.pushed
        && (answers(message) || message.is_error || Boolean(message.result));
      if (!woken && !mine) return;
      beginTurn(mine);
    }
    endTurn(message);
  }
}

// A wakeup Claude schedules starts a turn of its own when its timer ends, and the SDK does not
// list it as a background task. Until it ends, the session must stay alive, so it counts as a
// live task. Once it is due it is no longer live, and the turn it begins answers it.
function trackWakeups(message) {
  const blocks = Array.isArray(message.message?.content) ? message.message.content : [];
  for (const block of blocks) {
    if (block?.type !== 'tool_use' || block.name !== 'ScheduleWakeup' || !block.id) continue;
    if (block.input?.stop === true) {
      // The runtime cancels the pending wakeups; none will begin a turn.
      for (const [key, task] of tasks) if (task.wakeup) reportEnded(key);
      continue;
    }
    const delay = Math.min(3600, Math.max(WAKEUP_MIN_S, Number(block.input?.delaySeconds)));
    const id = `wakeup:${block.id}`;
    if (!Number.isFinite(delay) || delay <= 0 || tasks.has(id)) continue;
    const task = { live: true, wakeup: true };
    tasks.set(id, task);
    setTimeout(() => {
      task.live = false;
      awaitAnswers();
    }, delay * 1000);
  }
}

function reportUsage(message) {
  if (!message.parent_tool_use_id && message.message?.usage && current) {
    // The largest prompt of the turn is how full the context is, as in the chat of a local Claude.
    const usage = message.message.usage;
    const held = current.usage ?? {};
    current.usage = {
      inputTokens: Math.max(held.inputTokens ?? 0, usage.input_tokens ?? 0),
      cacheCreationInputTokens: Math.max(held.cacheCreationInputTokens ?? 0, usage.cache_creation_input_tokens ?? 0),
      cacheReadInputTokens: Math.max(held.cacheReadInputTokens ?? 0, usage.cache_read_input_tokens ?? 0),
    };
    reportContext();
  }
}

// An everyday Core uses the person's own Claude settings, MCP servers and skills.
// Read-only stays closed to them: an allow rule of theirs would answer for it.
function ownSettings() {
  return process.env.GRIMOIRE_CLAUDE_USER_SETTINGS === '1' && permissionMode !== 'read_only';
}

// What the vault itself offers: its commands, skills and agents (`.claude/commands`,
// `.claude/skills`, `.claude/agents`) and its CLAUDE.md. Claude reads all of them from the
// project settings source, which also brings that folder's permission `allow` rules and hooks:
// the vault's own, written there by the person (Grimoire's "Always allow" saves them), and what
// the local Claude runs with too. The vault's deny and ask rules still arrive through the
// `settings` of the turn, which no loaded file can outrank. `.mcp.json` stays unread, since
// the MCP config is strict. Set GRIMOIRE_CLAUDE_PROJECT_SETTINGS=0 to run without all of this.
function vaultSettings() {
  return !ownSettings() && process.env.GRIMOIRE_CLAUDE_PROJECT_SETTINGS !== '0';
}

// A work place is a repository, whose settings and hooks are its content. They are loaded only where
// the person said the place is trusted, and never for a mode they would answer for. The person's own
// settings stay as they are everywhere else.
function placeSettingSources() {
  if (permissionMode === 'read_only' || permissionMode === 'plan') return [];
  const own = ownSettings() ? ['user'] : [];
  return place.projectSettings === true ? [...own, 'project', 'local'] : own;
}

// Nothing of the vault. Where the folder's settings are not loaded, its CLAUDE.md is given as text:
// with the `project` source Claude reads it itself.
function placeSystemPrompt() {
  const append = placeSettingSources().includes('project') ? '' : projectInstructions(process.cwd());
  return { type: 'preset', preset: 'claude_code', ...(append ? { append } : {}) };
}

function settingSources() {
  if (place) return placeSettingSources();
  if (ownSettings()) return ['user', 'project', 'local'];
  return vaultSettings() ? ['project'] : [];
}

// The vault's "Enable Chrome extension" setting. Claude only offers the browser to an
// SDK session started with --chrome; its own "enabled by default" choice is not read.
function chromeEnabled(vaultRoot) {
  try {
    const file = path.join(vaultRoot, '.grimoire', 'grimoire-settings.json');
    return JSON.parse(readFileSync(file, 'utf8')).providerConfigs?.claude?.enableChrome === true;
  } catch {
    return false;
  }
}

// This worker exits when a turn ends, and Chrome then removes a tab group that holds only an
// empty new tab, so Claude would report a tab nobody can see. A group holding a page survives.
const CHROME_GUIDANCE = [
  'Browser tabs: never create or leave an empty tab. Open the target URL immediately with',
  '`navigate` (use `newTab: true` when a new tab is needed). If `tabs_context_mcp` with',
  '`createIfEmpty: true` creates a blank tab, navigate it to the URL in the same turn. An empty',
  'tab disappears when the turn ends.',
].join(' ');

// The one browser tool that only makes a blank tab; `navigate` with `newTab` opens a page instead.
const CHROME_BLOCKED_TOOLS = ['mcp__claude-in-chrome__tabs_create_mcp'];

// Claude Code compacts the conversation by itself once it is this many tokens long; it
// accepts a window between these bounds and a person's own choice is held to them.
const AUTO_COMPACT_MIN = 100_000;
const AUTO_COMPACT_MAX = 1_000_000;

function runtimeSettings(turn) {
  const settings = {};
  if (turn.permissionRules) settings.permissions = turn.permissionRules;
  const tokens = Number(turn.autoCompactTokens);
  if (Number.isFinite(tokens) && tokens > 0) {
    settings.autoCompactWindow = Math.min(AUTO_COMPACT_MAX, Math.max(AUTO_COMPACT_MIN, Math.round(tokens)));
  }
  return Object.keys(settings).length ? settings : undefined;
}

function start(turn) {
  permissionMode = turn.permissionMode;
  place = turn.place;
  // Only a project turn names the vault root; any other turn runs in it. A work place is not the
  // vault, so a Grimoire settings file in it turns nothing on.
  const chrome = !place && permissionMode !== 'read_only' && chromeEnabled(turn.vaultRoot ?? process.cwd());
  resumed = Boolean(turn.resumeSessionId);
  sdk = query({
    prompt: userMessages(),
    options: {
      cwd: process.cwd(),
      pathToClaudeCodeExecutable: process.argv[2],
      resume: turn.resumeSessionId ?? undefined,
      model: turn.model ?? undefined,
      effort: turn.reasoning ?? undefined,
      includePartialMessages: true,
      settingSources: settingSources(),
      // Loaded settings bring the working folder's CLAUDE.md with them, so only the vault's
      // own (when the turn runs below it) or, with nothing loaded, both are added by hand.
      systemPrompt: place ? placeSystemPrompt() : ownSettings()
        ? { type: 'preset', preset: 'claude_code', ...(chrome ? { append: CHROME_GUIDANCE } : {}) }
        : {
          type: 'preset', preset: 'claude_code',
          append: [
            vaultSettings()
              ? vaultOnlyInstructions(turn.vaultRoot, process.cwd())
              : instructionsFor(turn.vaultRoot, process.cwd()),
            chrome ? CHROME_GUIDANCE : '',
          ].filter(Boolean).join('\n\n'),
        },
      tools: permissionMode === 'read_only'
        ? [...READ_ONLY_TOOLS, 'AskUserQuestion']
        : { type: 'preset', preset: 'claude_code' },
      mcpServers: turn.mcpServers ?? {},
      // In a work place only the servers Core passes: neither its `.mcp.json` nor the person's own.
      strictMcpConfig: Boolean(place) || !ownSettings(),
      // A project turn runs below the vault root, whose rules Claude would not read there.
      ...(runtimeSettings(turn) ? { settings: runtimeSettings(turn) } : {}),
      ...(turn.additionalDirectories?.length ? { additionalDirectories: turn.additionalDirectories } : {}),
      permissionMode: SDK_MODES[permissionMode],
      canUseTool: decide,
      ...(chrome ? { extraArgs: { chrome: null }, disallowedTools: CHROME_BLOCKED_TOOLS } : {}),
    },
  });
  void (async () => {
    for await (const message of sdk) onMessage(message);
    if (!inputClosed) fail();
    process.exit(0);
  })().catch(error => fail(error?.message));
}

async function onFrame(frame) {
  // Core asks before it gives a turn in a work place; a worker that does not know the question ends
  // on it, so it is never given one.
  if (frame.type === 'declare') {
    send({ type: 'declared', places: 1, worktrees: 1 });
  } else if (frame.type === 'turn') {
    if (person || typeof frame.prompt !== 'string' || !Object.hasOwn(SDK_MODES, frame.permissionMode)) fail();
    person = { turnId: frame.turnId, prompt: turnContent(frame), uuid: randomUUID(), pushed: false, cancelled: false };
    sessionId ??= frame.resumeSessionId ?? undefined;
    if (!sdk) start(frame);
    else if (frame.permissionMode !== permissionMode) {
      // The person can enter or leave plan mode between turns, in a session that stays open.
      permissionMode = frame.permissionMode;
      await sdk.setPermissionMode(SDK_MODES[permissionMode]);
    }
    handOver();
  } else if (frame.type === 'tool_decision') {
    decisions.get(frame.requestId)?.(frame);
    decisions.delete(frame.requestId);
  } else if (frame.type === 'interrupt') {
    if (person && frame.turnId === person.turnId) {
      person.cancelled = true;
      if (current && !current.woken) stopTurn();
      else handOver();
    } else if (current?.woken && !finishedTurns.has(frame.turnId)) {
      stopTurn();
    }
  } else if (frame.type === 'stop_task') {
    await sdk?.stopTask(frame.taskId);
    clearTimeout(tasks.get(frame.taskId)?.timer);
    tasks.delete(frame.taskId);
    send({ type: 'task_stopped', liveTasks: liveTasks() });
  } else if (frame.type === 'close') {
    inputClosed = true;
    wakeInput?.();
    if (!sdk) process.exit(0);
  } else {
    fail();
  }
}

createInterface({ input: process.stdin })
  .on('line', line => {
    void Promise.resolve().then(() => onFrame(JSON.parse(line))).catch(fail);
  })
  .on('close', () => {
    inputClosed = true;
    wakeInput?.();
    if (!sdk) process.exit(0);
  });
