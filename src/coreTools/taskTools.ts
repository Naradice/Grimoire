import { randomUUID } from 'node:crypto';

import type { McpToolCallResult, McpToolDefinition } from '../core/mcp/grimoireToolDefinitions';
import type { CoreCall } from './serviceTools';

/**
 * Tasks between agents. These tools only relay to Core, which takes the calling agent
 * from the thread's key, never from an argument, and decides who may do what.
 */
const TASK_ID = { type: 'string', description: 'The task id.' };
const TEXT = { type: 'string', description: 'What to say. Keep it short; it is read by another agent.' };

export const TASK_TOOL_DEFINITIONS: readonly McpToolDefinition[] = [
  {
    name: 'delegate_task',
    description:
      'Hand a piece of work to another agent. You are woken once when it finishes, fails or needs '
      + 'input; do not poll it and do not wait in this turn.',
    inputSchema: {
      type: 'object',
      properties: {
        assigneeAgent: { type: 'string', description: 'The agent to do the work.' },
        text: TEXT,
        parentTaskId: { type: 'string', description: 'The task you are working on, if this is part of it.' },
      },
      required: ['assigneeAgent', 'text'],
    },
  },
  {
    name: 'report_task',
    description: 'Report the state of a task assigned to you. Finish every task with TASK_STATE_COMPLETED or TASK_STATE_FAILED. '
      + 'When a person must answer, call ask_human and end your turn: the task waits for the answer by itself. '
      + 'Put a question for whoever gave you the task in message_task. '
      + 'A task you are woken for is already working, so report TASK_STATE_WORKING only to share progress. '
      + 'It is working again when the answer reaches you: report the result then.',
    inputSchema: {
      type: 'object',
      properties: {
        taskId: TASK_ID,
        state: {
          type: 'string',
          enum: ['TASK_STATE_WORKING', 'TASK_STATE_INPUT_REQUIRED', 'TASK_STATE_COMPLETED', 'TASK_STATE_FAILED'],
        },
        text: TEXT,
      },
      required: ['taskId', 'state'],
    },
  },
  {
    name: 'get_task',
    description: 'Read a task you are part of: its state, recent messages and artifacts. '
      + 'A wake already carries the report, so read the task only for what it says was left out.',
    inputSchema: { type: 'object', properties: { taskId: TASK_ID }, required: ['taskId'] },
  },
  {
    name: 'list_tasks',
    description: 'List the tasks you are part of.',
    inputSchema: {
      type: 'object',
      properties: { state: { type: 'string' }, pageToken: { type: 'string' } },
    },
  },
  {
    name: 'message_task',
    description: 'Send a message about a task to the agent on the other side of it.',
    inputSchema: {
      type: 'object',
      properties: {
        taskId: TASK_ID,
        text: TEXT,
        intent: { type: 'string', enum: ['question', 'revision_request', 'info'] },
      },
      required: ['taskId', 'text'],
    },
  },
  {
    name: 'cancel_task',
    description: 'Cancel a task you delegated.',
    inputSchema: { type: 'object', properties: { taskId: TASK_ID }, required: ['taskId'] },
  },
];

const ROUTES: Readonly<Record<string, string>> = {
  delegate_task: 'delegate',
  report_task: 'report',
  get_task: 'get',
  list_tasks: 'list',
  message_task: 'message',
  cancel_task: 'cancel',
};

/** The tools that change something carry an id, so Core applies each call once. */
const WITH_OPERATION = new Set(['delegate_task', 'report_task', 'message_task']);

export function isTaskTool(name: string): boolean {
  return Object.hasOwn(ROUTES, name);
}

export async function callTaskTool(
  name: string,
  args: Record<string, unknown>,
  core: CoreCall,
): Promise<McpToolCallResult> {
  const body = WITH_OPERATION.has(name) ? { ...args, operationId: randomUUID() } : args;
  const answer = await core('POST', `/tools/tasks/${ROUTES[name]}`, body);
  if (answer.status === 200) return { content: [{ type: 'text', text: JSON.stringify(answer.body) }] };
  const refused = (answer.body as { error?: string }).error;
  const text = answer.status === 422
    ? `Core did not accept the arguments of ${name}; check them against the tool's schema.`
    : `Core refused ${name} (HTTP ${answer.status}${refused ? `, ${refused}` : ''}).`;
  return { content: [{ type: 'text', text }], isError: true };
}
