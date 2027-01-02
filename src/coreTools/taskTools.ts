import { randomUUID } from 'node:crypto';

import type { McpToolCallResult, McpToolDefinition } from '../core/mcp/grimoireToolDefinitions';
import type { CoreCall } from './serviceTools';

/**
 * Tasks between agents. These tools only relay to Core, which takes the calling agent
 * from the thread's key, never from an argument, and decides who may do what.
 */
const TASK_ID = { type: 'string', description: 'The task id.' };
const TEXT = { type: 'string', description: 'What to say. Keep it short; it is read by another agent.' };
const ASSIGNEE = { type: 'string', description: 'The agent to do the work.' };
const GROUP = {
  groupId: {
    type: 'string',
    description: 'A short name of yours for tasks that belong together. You are woken for them as sync says.',
  },
  sync: {
    type: 'string',
    enum: ['all', 'any', 'manual'],
    description: 'all (default): one wake when every task has ended. any: at the first that completes; '
      + 'the others keep running. manual: no wake for completions. Failures and questions always reach you.',
  },
  failFast: { type: 'boolean', description: 'Cancel the rest of the group when one fails.' },
};

/** Where the work runs, as `start_thread` takes it. Left out, it runs where the delegating thread does. */
const RUNS_ON = {
  provider: { type: 'string', description: 'A provider, as list_thread_models names it. Leave out to use this thread\'s.' },
  model: { type: 'string', description: 'One of that provider\'s models, as list_thread_models lists them.' },
  reasoning: { type: 'string', description: 'One of that model\'s reasoning levels.' },
};

export const TASK_TOOL_DEFINITIONS: readonly McpToolDefinition[] = [
  {
    name: 'delegate_task',
    description:
      'Hand a piece of work to another agent. You are woken once when it finishes, fails or needs '
      + 'input; do not poll it and do not wait in this turn.',
    inputSchema: {
      type: 'object',
      properties: {
        assigneeAgent: ASSIGNEE,
        text: TEXT,
        parentTaskId: { type: 'string', description: 'The task you are working on, if this is part of it.' },
        followsTaskId: {
          type: 'string',
          description: 'An ended task you gave this agent: the same agent carries on from it, remembering it. '
            + 'Use this to ask for changes or additions. Leave provider, model and reasoning out.',
        },
        ...RUNS_ON,
        ...GROUP,
        dependsOn: {
          type: 'array',
          items: { type: 'string' },
          description: 'Ids of tasks you delegated that must complete first. If one fails, this one is canceled.',
        },
      },
      required: ['assigneeAgent', 'text'],
    },
  },
  {
    name: 'delegate_tasks',
    description: 'Hand several pieces of work to other agents at once, as one group. Prefer it to several '
      + 'delegate_task calls when you need the results together. Do not poll and do not wait in this turn.',
    inputSchema: {
      type: 'object',
      properties: {
        ...GROUP,
        tasks: {
          type: 'array',
          minItems: 1,
          maxItems: 16,
          items: {
            type: 'object',
            properties: {
              assigneeAgent: ASSIGNEE,
              text: TEXT,
              ...RUNS_ON,
              after: {
                type: 'array',
                items: { type: 'integer', minimum: 0 },
                description: 'Places in this list, from 0, of earlier tasks that must complete first.',
              },
            },
            required: ['assigneeAgent', 'text'],
          },
        },
      },
      required: ['groupId', 'tasks'],
    },
  },
  {
    name: 'seal_group',
    description: 'Say that a group you filled with delegate_task has all its tasks. '
      + 'A group nobody seals is sealed after a minute without a new task.',
    inputSchema: { type: 'object', properties: { groupId: GROUP.groupId }, required: ['groupId'] },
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
      + 'A wake already carries the report, so read the task only for what it says was left out. '
      + 'metadata["grimoire.metrics"] holds what Core recorded of time, waits, background work and tokens: '
      + 'quote it in a report instead of measuring, and say "unknown" where it is null.',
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
        intent: {
          type: 'string',
          enum: ['question', 'answer', 'revision_request', 'info', 'stand_by'],
          description: 'question and revision_request wake the other side; answer wakes whoever asked; info waits to be read. '
            + 'Whatever you send to a task that waits for input sets its agent to work again, except stand_by: '
            + 'use it to say stop, hold or wait. The task then waits, waking nobody, until you send something else.',
        },
      },
      required: ['taskId', 'text'],
    },
  },
  {
    name: 'cancel_task',
    description: 'Cancel a task you delegated. Use it when the work is no longer wanted; to pause it, send message_task with intent stand_by.',
    inputSchema: { type: 'object', properties: { taskId: TASK_ID }, required: ['taskId'] },
  },
];

const ROUTES: Readonly<Record<string, string>> = {
  delegate_task: 'delegate',
  delegate_tasks: 'delegate-many',
  seal_group: 'seal-group',
  report_task: 'report',
  get_task: 'get',
  list_tasks: 'list',
  message_task: 'message',
  cancel_task: 'cancel',
};

/** The tools that change something carry an id, so Core applies each call once. */
const WITH_OPERATION = new Set(['delegate_task', 'delegate_tasks', 'report_task', 'message_task']);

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
