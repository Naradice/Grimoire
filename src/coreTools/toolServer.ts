import { randomUUID } from 'node:crypto';
import * as http from 'node:http';

import type { AskHumanArgs, AskHumanOutcome, HumanAsker } from '../core/inbox/askHuman';
import type { InboxOrigin } from '../core/inbox/types';
import { INBOX_LIMITS, normalizeQuestion, validateAskHumanArgs } from '../core/inbox/validation';
import { buildWordstationCreateItemPayload, deriveSourceKey } from '../core/inbox/wordstationProtocol';
import {
  ASK_HUMAN_TOOL_NAME,
  CLARIFY_HUMAN_REQUEST_TOOL_NAME,
  executeGrimoireTool,
  getGrimoireToolDefinitions,
  type GrimoireToolCapabilities,
  type McpToolCallResult,
  WITHDRAW_HUMAN_REQUEST_TOOL_NAME,
} from '../core/mcp/grimoireToolDefinitions';
import { callServiceTool, isServiceTool, SERVICE_TOOL_DEFINITIONS } from './serviceTools';
import { callTaskServiceTool, listTaskServiceTools } from './taskServiceTools';
import { callTaskTool, isTaskTool, TASK_TOOL_DEFINITIONS } from './taskTools';

/** Core's description of the calling thread (`GET /tools/inbox/context`). */
interface ThreadContext {
  readonly vaultName?: string;
  readonly vaultId?: string;
  readonly pluginServerUrl?: string;
  readonly tools: readonly string[];
  readonly origin: InboxOrigin;
  readonly openItems: readonly { readonly id: string; readonly question: string }[];
  readonly openInVault: number;
  readonly added: readonly { readonly id: string; readonly sourceKey: string | null }[];
}

export interface ToolServerEnvironment {
  /** Read on every call: a restarted Core keeps its address but not its token. */
  readonly coreUrl: () => string;
  /** The thread's key. */
  readonly key: string;
  readonly now: () => Date;
}

const REQUEST_TIMEOUT_MS = 30_000;
/** Over Core's own limit for a Task service call, so that Core is the one that gives up. */
const SERVICE_CALL_TIMEOUT_MS = 100_000;
const UNKEPT = ' Core has saved it, but it has not reached the inbox server yet; Core will send it.';
const CLOSED = 'Obsidian is closed, so this tool cannot run now. Try again later, or say so in your reply.';
const ASK_HUMAN_IN_A_TASK = 'While you work on a task this blocks the task: once your turn ends it waits for '
  + 'the answer, and whoever gave you the task is not told until then. Ask only what you cannot finish without.';

const INBOX_TOOLS = new Set([ASK_HUMAN_TOOL_NAME, WITHDRAW_HUMAN_REQUEST_TOOL_NAME]);

/** Answers one JSON-RPC line, or nothing for a notification. */
export async function handleToolMessage(
  line: string,
  environment: ToolServerEnvironment,
): Promise<string | undefined> {
  let message: { id?: unknown; method?: unknown; params?: Record<string, unknown> };
  try {
    message = JSON.parse(line) as typeof message;
  } catch {
    return undefined;
  }
  const { id, method } = message;
  if (id === undefined || typeof method !== 'string') return undefined;
  const reply = (result: unknown) => JSON.stringify({ jsonrpc: '2.0', id, result });

  try {
    if (method === 'initialize') {
      return reply({
        protocolVersion: '2024-11-05',
        capabilities: { tools: {} },
        serverInfo: { name: 'grimoire', version: '1' },
      });
    }
    if (method === 'ping') return reply({});
    if (method === 'tools/list') {
      const context = await readContext(environment);
      // wordstation takes no clarification, so it is not offered.
      const tools = getGrimoireToolDefinitions(capabilitiesOf(context, environment))
        .filter(tool => tool.name !== CLARIFY_HUMAN_REQUEST_TOOL_NAME);
      const tasks = TASK_TOOL_DEFINITIONS.filter(tool => context.tools.includes(tool.name));
      // On a thread that reports tasks, a question to a person also holds the task.
      const offered = context.tools.includes('report_task')
        ? tools.map(tool => tool.name === ASK_HUMAN_TOOL_NAME
          ? { ...tool, description: `${tool.description} ${ASK_HUMAN_IN_A_TASK}` }
          : tool)
        : tools;
      const own = [...offered, ...SERVICE_TOOL_DEFINITIONS, ...tasks];
      const taken = new Set<string>(own.map(tool => tool.name));
      const awaited = (await listTaskServiceTools((verb, route) => core(environment, verb, route)))
        .filter(tool => !taken.has(tool.name));
      return reply({ tools: [...own, ...awaited] });
    }
    if (method === 'tools/call') {
      return reply(await callTool(line, message.params ?? {}, environment));
    }
    return JSON.stringify({ jsonrpc: '2.0', id, error: { code: -32601, message: 'Method not found' } });
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    return method === 'tools/call'
      ? reply(failure(`Grimoire Core could not be reached (${reason}). Ask the person in your reply instead.`))
      : JSON.stringify({ jsonrpc: '2.0', id, error: { code: -32603, message: reason } });
  }
}

async function callTool(
  line: string,
  params: Record<string, unknown>,
  environment: ToolServerEnvironment,
): Promise<McpToolCallResult> {
  const name = typeof params.name === 'string' ? params.name : '';
  const args = params.arguments && typeof params.arguments === 'object'
    ? params.arguments as Record<string, unknown>
    : {};
  if (isServiceTool(name)) {
    return callServiceTool(name, args, (method, route, body) => core(environment, method, route, body));
  }
  const context = await readContext(environment);
  if (!context.tools.includes(name)) {
    const relay = (method: string, route: string, body?: unknown) => core(environment, method, route, body);
    if ((await listTaskServiceTools(relay)).some(tool => tool.name === name)) {
      return callTaskServiceTool(name, args, relay);
    }
    return failure(`The ${name} tool is not available in this conversation.`);
  }
  if (isTaskTool(name)) {
    return callTaskTool(name, args, (method, route, body) => core(environment, method, route, body));
  }
  if (!INBOX_TOOLS.has(name)) return forward(line, context.pluginServerUrl);

  let queued = false;
  const result = await executeGrimoireTool(
    capabilitiesOf(context, environment, () => { queued = true; }), name, args,
  );
  const [first] = result.content;
  return queued && first ? { content: [{ type: 'text', text: first.text + UNKEPT }] } : result;
}

/** Stands in for the plugin's ports: inbox calls go to Core, the rest only name their tools. */
function capabilitiesOf(
  context: ThreadContext,
  environment: ToolServerEnvironment,
  onQueued: () => void = () => {},
): GrimoireToolCapabilities {
  const offered = (tool: string) => context.tools.includes(tool);
  const elsewhere = () => Promise.reject(new Error('This tool runs in the plugin.'));
  return {
    ...(offered('start_thread')
      ? {
        threadSpawner: offered('list_thread_models')
          ? Object.assign(() => elsewhere(), { listModels: () => '' })
          : elsewhere,
      }
      : {}),
    ...(offered('send_to_thread') ? { threadSender: elsewhere } : {}),
    ...(offered('close_thread') ? { threadCloser: elsewhere } : {}),
    ...(offered(ASK_HUMAN_TOOL_NAME) ? { humanAsker: askerFor(context, environment, onQueued) } : {}),
    ...(offered('inbox_status') ? { childInboxReader: elsewhere } : {}),
  };
}

function askerFor(context: ThreadContext, environment: ToolServerEnvironment, onQueued: () => void): HumanAsker {
  return {
    ask: async (args): Promise<AskHumanOutcome> => {
      const planned = plan(args, context, environment.now());
      if ('ok' in planned) return planned;
      const answer = await core(environment, 'POST', '/tools/inbox/items', {
        operationId: randomUUID(),
        request: planned.request,
      });
      const body = answer.body as { status?: string; id?: string; deduplicated?: boolean; message?: string };
      if (answer.status !== 200 || !body.id) {
        return {
          ok: false,
          reason: 'unavailable',
          message: `The inbox did not take the item (${body.message ?? `HTTP ${answer.status}`}). `
            + 'Ask the person in your reply instead.',
        };
      }
      if (body.status === 'queued') onQueued();
      return {
        ok: true,
        id: body.id,
        title: planned.title,
        duplicate: body.deduplicated === true,
        options: planned.options,
      };
    },
    withdraw: async id => {
      if (!/^[\w-]{1,128}$/.test(id)) return notFound(id);
      const answer = await core(environment, 'POST', `/tools/inbox/items/${id}/withdraw`, {});
      const body = answer.body as { status?: string; message?: string };
      if (answer.status === 404) return notFound(id);
      if (answer.status !== 200 || body.status === 'refused') {
        return {
          ok: false,
          reason: 'not-open',
          message: `Inbox item ${id} was not withdrawn (${body.message ?? `HTTP ${answer.status}`}).`,
        };
      }
      if (body.status === 'queued') onQueued();
      return { ok: true, id };
    },
    clarify: () => Promise.resolve({
      ok: false, reason: 'unavailable', message: 'Clarifications are not supported by this inbox.',
    }),
  };
}

function notFound(id: string) {
  return { ok: false, reason: 'not-found', message: `This conversation has no inbox item ${id}.` } as const;
}

/** The checks `WordstationInboxStore.register` makes, against what Core last heard. */
function plan(args: AskHumanArgs, context: ThreadContext, now: Date):
  | AskHumanOutcome
  | { request: unknown; title: string; options: readonly { id: string; label: string }[] } {
  const pad = (value: number) => String(value).padStart(2, '0');
  const today = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
  const validation = validateAskHumanArgs(args, today);
  if (!validation.ok) return { ok: false, reason: 'invalid', message: validation.message };
  const value = validation.value;
  const options = (value.options ?? []).map(({ id, label }) => ({ id, label }));

  const question = normalizeQuestion(value.question);
  const duplicate = context.openItems.find(item => normalizeQuestion(item.question) === question);
  if (duplicate) {
    return { ok: true, id: duplicate.id, title: value.title, duplicate: true, options };
  }
  const sourceKey = deriveSourceKey(context.origin.conversationId, value.question, context.vaultId);
  const known = new Set(context.openItems.map(item => item.id));
  const added = context.added.filter(item => !known.has(item.id) && item.sourceKey !== sourceKey).length;
  if (context.openItems.length + added >= INBOX_LIMITS.openPerConversation) {
    return {
      ok: false,
      reason: 'limit-thread',
      message: `This conversation already has ${INBOX_LIMITS.openPerConversation} open inbox items. `
        + 'Wait for answers, or withdraw one you no longer need with withdraw_human_request.',
    };
  }
  if (context.openInVault + added >= INBOX_LIMITS.openPerVault) {
    return {
      ok: false,
      reason: 'limit-vault',
      message: `The inbox is full (${INBOX_LIMITS.openPerVault} open items in this vault); `
        + 'tell the person in your reply instead.',
    };
  }
  return {
    request: buildWordstationCreateItemPayload(value, context.origin, sourceKey, context.vaultName, context.vaultId),
    title: value.title,
    options,
  };
}

/** Hands a thread tool to the plugin's own server, which only answers while Obsidian runs. */
async function forward(line: string, pluginServerUrl: string | undefined): Promise<McpToolCallResult> {
  if (!pluginServerUrl) return failure(CLOSED);
  try {
    const answer = await send(pluginServerUrl, 'POST', undefined, line);
    const result = (JSON.parse(answer.body) as { result?: McpToolCallResult }).result;
    return result ?? failure(CLOSED);
  } catch {
    return failure(CLOSED);
  }
}

function failure(text: string): McpToolCallResult {
  return { content: [{ type: 'text', text }], isError: true };
}

async function readContext(environment: ToolServerEnvironment): Promise<ThreadContext> {
  const answer = await core(environment, 'GET', '/tools/inbox/context');
  if (answer.status !== 200) throw new Error(`HTTP ${answer.status}`);
  return answer.body as ThreadContext;
}

async function core(
  environment: ToolServerEnvironment,
  method: string,
  route: string,
  body?: unknown,
): Promise<{ status: number; body: unknown }> {
  const answer = await send(
    new URL(route, environment.coreUrl()).href, method, environment.key,
    body === undefined ? undefined : JSON.stringify(body),
    route.startsWith('/tools/service/call/') ? SERVICE_CALL_TIMEOUT_MS : REQUEST_TIMEOUT_MS,
  );
  let parsed: unknown = {};
  try {
    parsed = JSON.parse(answer.body);
  } catch {
    // A refusal has no body.
  }
  return { status: answer.status, body: parsed };
}

function send(
  url: string, method: string, key?: string, body?: string, timeout = REQUEST_TIMEOUT_MS,
): Promise<{ status: number; body: string }> {
  return new Promise((resolve, reject) => {
    const request = http.request(url, {
      method,
      agent: false,
      timeout,
      headers: {
        ...(key ? { Authorization: `Bearer ${key}` } : {}),
        ...(body === undefined
          ? {}
          : { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(body) }),
      },
    }, response => {
      let text = '';
      response.setEncoding('utf8');
      response.on('data', (chunk: string) => { text += chunk; });
      response.on('end', () => resolve({ status: response.statusCode ?? 0, body: text }));
      response.on('error', reject);
    });
    request.on('timeout', () => request.destroy(new Error('No answer in time.')));
    request.on('error', reject);
    request.end(body);
  });
}
