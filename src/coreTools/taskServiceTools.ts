/**
 * The Task service's tools (`core/docs/task-service.md`). Core says which there are and carries the
 * calls; who is calling is Core's to say, from the thread's key.
 */
import type { McpToolCallResult } from '../core/mcp/grimoireToolDefinitions';

export interface TaskServiceTool {
  readonly name: string;
  readonly description: string;
  readonly inputSchema: unknown;
  readonly annotations: { readonly readOnlyHint: boolean };
}

type CoreRequest = (
  method: string, route: string, body?: unknown,
) => Promise<{ status: number; body: unknown }>;

/** None where Core has no Task service set up, or is older than the feature. */
export async function listTaskServiceTools(core: CoreRequest): Promise<readonly TaskServiceTool[]> {
  try {
    const answer = await core('GET', '/tools/service/tools');
    if (answer.status !== 200) return [];
    const { tools } = answer.body as {
      tools?: { name: string; description?: string; inputSchema?: unknown; readOnly?: boolean }[];
    };
    return (tools ?? []).map(tool => ({
      name: tool.name,
      description: tool.description ?? '',
      inputSchema: tool.inputSchema ?? { type: 'object' },
      annotations: { readOnlyHint: tool.readOnly === true },
    }));
  } catch {
    return [];
  }
}

/**
 * A call that never left says so apart from one whose outcome nobody knows: only the first may be
 * told "you are not waiting".
 */
export async function callTaskServiceTool(
  name: string,
  args: Record<string, unknown>,
  core: CoreRequest,
): Promise<McpToolCallResult> {
  let answer: { status: number; body: unknown };
  try {
    answer = await core('POST', `/tools/service/call/${encodeURIComponent(name)}`, { arguments: args });
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === 'ECONNREFUSED' ? unreachable() : unknown();
  }
  const body = answer.body as { result?: unknown; error?: { code?: string; message?: string } };
  if (answer.status === 200 && body.result !== undefined) {
    return { content: [{ type: 'text', text: JSON.stringify(body.result) }] };
  }
  if (body.error?.code) return failure(body.error.code, body.error.message ?? '');
  // Core refused it before passing it on.
  return answer.status >= 400 && answer.status < 500 ? unreachable() : unknown();
}

function unreachable(): McpToolCallResult {
  return failure(
    'task_service_unreachable',
    'The Task service could not be reached: nothing was registered; you are not waiting.',
  );
}

function unknown(): McpToolCallResult {
  return failure(
    'task_service_unknown',
    'The outcome is unknown; call list_waits or repeat the same call, it is idempotent.',
  );
}

function failure(code: string, message: string): McpToolCallResult {
  return { content: [{ type: 'text', text: `${code}: ${message}` }], isError: true };
}
