import type { McpToolCallResult, McpToolDefinition } from '../core/mcp/grimoireToolDefinitions';

/**
 * Services outlive the run that starts them, so Core owns them. These tools only
 * relay to Core, which takes the project from the thread's key, never from an argument.
 */
export const START_SERVICE_TOOL_NAME = 'start_service';
export const STOP_SERVICE_TOOL_NAME = 'stop_service';
export const SERVICE_STATUS_TOOL_NAME = 'service_status';
export const SERVICE_LOGS_TOOL_NAME = 'service_logs';

const NAME = { type: 'string', description: 'The service name, unique within the project.' };

export const SERVICE_TOOL_DEFINITIONS: readonly McpToolDefinition[] = [
  {
    name: START_SERVICE_TOOL_NAME,
    description:
      'Start a long-running process (a server, a watcher) that keeps running after this thread ends. '
      + 'Core starts it and owns it; nothing you start any other way survives the end of your run. '
      + 'The command is an executable and an argument array, never a shell string: to run a script, '
      + 'start cmd.exe or pwsh with its arguments. If the name is already running, pass replace to '
      + 'stop it and start again in one call. With ports, the call returns running only once every '
      + 'port accepts a connection on 127.0.0.1.',
    inputSchema: {
      type: 'object',
      properties: {
        name: NAME,
        executable: { type: 'string', description: 'An absolute path, or the name of a program on PATH.' },
        args: { type: 'array', items: { type: 'string' }, description: 'Arguments, one per element.' },
        cwd: { type: 'string', description: 'An absolute path to an existing directory.' },
        ports: {
          type: 'array',
          items: { type: 'integer', minimum: 1, maximum: 65535 },
          description: 'Local ports the service should be listening on once it is up.',
        },
        replace: { type: 'boolean', description: 'Stop a running service of this name first.' },
      },
      required: ['name', 'executable', 'cwd'],
    },
  },
  {
    name: STOP_SERVICE_TOOL_NAME,
    description: 'Stop a service of this project, with every process it started.',
    inputSchema: { type: 'object', properties: { name: NAME }, required: ['name'] },
  },
  {
    name: SERVICE_STATUS_TOOL_NAME,
    description: 'List the services of this project: running ones first, then recently ended ones with their exit code.',
    inputSchema: { type: 'object', properties: { name: { ...NAME, description: 'Only this service.' } } },
  },
  {
    name: SERVICE_LOGS_TOOL_NAME,
    description: 'The last lines a service of this project wrote to its output.',
    inputSchema: {
      type: 'object',
      properties: {
        name: NAME,
        tail: { type: 'integer', minimum: 1, maximum: 500, description: 'How many lines; 50 by default.' },
      },
      required: ['name'],
    },
  },
];

const ROUTES: Readonly<Record<string, string>> = {
  [START_SERVICE_TOOL_NAME]: 'start',
  [STOP_SERVICE_TOOL_NAME]: 'stop',
  [SERVICE_STATUS_TOOL_NAME]: 'status',
  [SERVICE_LOGS_TOOL_NAME]: 'logs',
};

export function isServiceTool(name: string): boolean {
  return Object.hasOwn(ROUTES, name);
}

export type CoreCall = (method: string, route: string, body: unknown) => Promise<{ status: number; body: unknown }>;

export async function callServiceTool(
  name: string,
  args: Record<string, unknown>,
  core: CoreCall,
): Promise<McpToolCallResult> {
  const answer = await core('POST', `/tools/services/${ROUTES[name]}`, args);
  if (answer.status === 422 || answer.status === 400) {
    return failed(`Core did not accept the arguments of ${name}; check them against the tool's schema.`);
  }
  if (answer.status !== 200) return failed(`Core could not run ${name} (HTTP ${answer.status}).`);
  const body = answer.body as { status?: string; message?: string };
  const bad = body.status === 'refused' || body.status === 'failed' || body.status === 'not_found';
  return {
    content: [{ type: 'text', text: JSON.stringify(body) }],
    ...(bad ? { isError: true } : {}),
  };
}

function failed(text: string): McpToolCallResult {
  return { content: [{ type: 'text', text }], isError: true };
}
