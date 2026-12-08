import type {
  AskHumanArgs,
  AskHumanOutcome,
  ChildInboxReader,
  HumanAsker,
} from '../inbox/askHuman';
import type { ThreadSpawner } from '../threads/threadSpawn';

export const GRIMOIRE_TOOL_SERVER_NAME = 'grimoire';
export const START_THREAD_TOOL_NAME = 'start_thread';
export const ASK_HUMAN_TOOL_NAME = 'ask_human';
export const WITHDRAW_HUMAN_REQUEST_TOOL_NAME = 'withdraw_human_request';
export const INBOX_STATUS_TOOL_NAME = 'inbox_status';

export interface GrimoireToolCapabilities {
  readonly threadSpawner?: ThreadSpawner;
  readonly humanAsker?: HumanAsker;
  readonly childInboxReader?: ChildInboxReader;
}

export interface McpToolDefinition {
  readonly name: string;
  readonly description: string;
  readonly inputSchema: Record<string, unknown>;
}

export interface McpToolContentItem {
  readonly type: 'text';
  readonly text: string;
}

export interface McpToolCallResult {
  readonly content: readonly McpToolContentItem[];
  readonly isError?: boolean;
}

function textResult(value: string): McpToolCallResult {
  return { content: [{ type: 'text', text: value }] };
}

function errorResult(value: string): McpToolCallResult {
  return { content: [{ type: 'text', text: value }], isError: true };
}

function describeRegistered(outcome: Extract<AskHumanOutcome, { ok: true }>): string {
  const marker = `"[Grimoire inbox ${outcome.id}]"`;
  const head = outcome.duplicate
    ? `This question is already registered as inbox item ${outcome.id} ("${outcome.title}") and is still waiting `
      + `for a person. The answer will arrive in this conversation as a message beginning ${marker}. `
      + 'Do not wait for it: carry on with work that does not depend on it.'
    : `Registered inbox item ${outcome.id} ("${outcome.title}"). It is waiting for a person. The answer will arrive `
      + `in this conversation as a message beginning ${marker}. Do not wait for it: carry on `
      + 'with work that does not depend on it.';
  if (outcome.options.length === 0) return head;
  return `${head}\nOptions: ${outcome.options.map(option => `${option.id} = ${option.label}`).join(', ')}.`;
}

export const ASK_HUMAN_DEFINITION: McpToolDefinition = {
  name: ASK_HUMAN_TOOL_NAME,
  description:
    "Register a question or task that only a person can answer, in the person's Grimoire inbox. "
    + 'Use it for a `decision` a person must make, or a `task` only a person can do (a login, a key, '
    + 'a purchase, a look at a screen). Do not use it to ask for information you can read from the vault. '
    + 'Mark the option you recommend with `recommended` when you have one. The call returns at once and does '
    + 'not wait: the answer arrives later in this conversation as a message, so write the question so it stands '
    + 'alone, with the material needed to decide in `detail` or `links`.',
  inputSchema: {
    type: 'object',
    properties: {
      kind: {
        type: 'string',
        enum: ['decision', 'task'],
        description:
          '"decision": the person chooses an option or writes an answer. "task": the person does something and marks it done.',
      },
      question: {
        type: 'string',
        description: 'What is being decided, or what the person must do. 1–300 characters, one line to read.',
      },
      detail: {
        type: 'string',
        description: 'Why a person is needed and the material to decide on. Markdown, at most 2000 characters.',
      },
      options: {
        type: 'array',
        description:
          'Decision only: 2–6 choices. Leave out for a question answered in words only. Not allowed on a task.',
        items: {
          type: 'object',
          properties: {
            label: { type: 'string', description: 'At most 80 characters.' },
            description: { type: 'string', description: 'At most 300 characters.' },
            recommended: { type: 'boolean', description: 'At most one option.' },
          },
          required: ['label'],
        },
      },
      allowFreeform: {
        type: 'boolean',
        description: 'Whether a written answer is accepted. Default true for a decision, false for a task.',
      },
      links: {
        type: 'array',
        items: { type: 'string' },
        description: 'Up to 8 vault-relative note paths, each optionally with #heading.',
      },
      due: {
        type: 'string',
        description: 'YYYY-MM-DD, not in the past. Only when there is a real date.',
      },
      title: {
        type: 'string',
        description: 'A short label for the inbox row. Defaults to the question.',
      },
    },
    required: ['kind', 'question'],
  },
};

export const WITHDRAW_HUMAN_REQUEST_DEFINITION: McpToolDefinition = {
  name: WITHDRAW_HUMAN_REQUEST_TOOL_NAME,
  description:
    'Withdraw an inbox item this conversation registered with ask_human and no longer needs answered. '
    + 'Works only while the item is still open; otherwise nothing changes.',
  inputSchema: {
    type: 'object',
    properties: {
      id: {
        type: 'string',
        description: 'The inbox item id ask_human returned.',
      },
    },
    required: ['id'],
  },
};

export const INBOX_STATUS_DEFINITION: McpToolDefinition = {
  name: INBOX_STATUS_TOOL_NAME,
  description:
    'Read what the threads you started asked a person through the inbox, and what the person answered, '
    + 'changed since your last call. Read-only: it marks nothing and delivers nothing. Pass back the cursor '
    + 'the previous call returned; without one you get everything unfinished plus what finished in the last 24 hours.',
  inputSchema: {
    type: 'object',
    properties: {
      since: {
        type: 'number',
        description: 'The cursor the previous inbox_status call returned.',
      },
    },
  },
};

export const START_THREAD_DEFINITION: McpToolDefinition = {
  name: START_THREAD_TOOL_NAME,
  description:
    'Start a new chat thread below this one, in the background. The new thread knows '
    + 'nothing of this conversation: put everything it needs in `message`, or in a file '
    + 'the message names. The call returns at once; it does not wait for the thread to finish.',
  inputSchema: {
    type: 'object',
    properties: {
      role: {
        type: 'string',
        description:
          'Vault-relative path of the role note the new thread is given, for example '
          + '"Development/Process/Role Developer.md". Only the roles this thread\'s own role allows.',
      },
      message: {
        type: 'string',
        description: "The new thread's first message.",
      },
      title: {
        type: 'string',
        description: 'A short tab title for the new thread.',
      },
      folder: {
        type: 'string',
        description:
          'Vault-relative folder of an open project tab to start the thread in, for example '
          + '"Development/finance". Without it, the new thread is in this thread\'s project.',
      },
    },
    required: ['role', 'message'],
  },
};

/** Returns the tools currently available given the provided capabilities. */
export function getGrimoireToolDefinitions(capabilities: GrimoireToolCapabilities): McpToolDefinition[] {
  const tools: McpToolDefinition[] = [];
  if (capabilities.threadSpawner) {
    tools.push(START_THREAD_DEFINITION);
  }
  if (capabilities.humanAsker) {
    tools.push(ASK_HUMAN_DEFINITION, WITHDRAW_HUMAN_REQUEST_DEFINITION);
  }
  if (capabilities.childInboxReader) {
    tools.push(INBOX_STATUS_DEFINITION);
  }
  return tools;
}

/** Executes a Grimoire MCP tool call. */
export async function executeGrimoireTool(
  capabilities: GrimoireToolCapabilities,
  name: string,
  args: Record<string, unknown> = {},
): Promise<McpToolCallResult> {
  switch (name) {
    case START_THREAD_TOOL_NAME: {
      if (!capabilities.threadSpawner) {
        return errorResult('The start_thread tool is not available in this conversation.');
      }
      const role = typeof args.role === 'string' ? args.role : '';
      const message = typeof args.message === 'string' ? args.message : '';
      const title = typeof args.title === 'string' ? args.title : undefined;
      const folder = typeof args.folder === 'string' ? args.folder : undefined;
      const outcome = await capabilities.threadSpawner({
        role,
        message,
        ...(title ? { title } : {}),
        ...(folder ? { folder } : {}),
      });
      return outcome.ok
        ? textResult(`Started "${outcome.title}" as thread ${outcome.threadId}. It is working in its own tab.`)
        : errorResult(outcome.message);
    }
    case ASK_HUMAN_TOOL_NAME: {
      if (!capabilities.humanAsker) {
        return errorResult('The ask_human tool is not available in this conversation.');
      }
      const kind = typeof args.kind === 'string' ? args.kind : 'decision';
      const question = typeof args.question === 'string' ? args.question : '';
      const detail = typeof args.detail === 'string' ? args.detail : undefined;
      const options = Array.isArray(args.options)
        ? args.options.map(opt => {
          const optRecord = (opt && typeof opt === 'object') ? (opt as Record<string, unknown>) : {};
          const label = typeof optRecord.label === 'string' ? optRecord.label : '';
          const description = typeof optRecord.description === 'string' ? optRecord.description : undefined;
          const recommended = typeof optRecord.recommended === 'boolean' ? optRecord.recommended : undefined;
          return {
            label,
            ...(description !== undefined ? { description } : {}),
            ...(recommended !== undefined ? { recommended } : {}),
          };
        })
        : undefined;
      const allowFreeform = typeof args.allowFreeform === 'boolean' ? args.allowFreeform : undefined;
      const links = Array.isArray(args.links)
        ? args.links.map(String)
        : undefined;
      const due = typeof args.due === 'string' ? args.due : undefined;
      const title = typeof args.title === 'string' ? args.title : undefined;

      const request: AskHumanArgs = {
        kind,
        question,
        ...(detail !== undefined ? { detail } : {}),
        ...(options !== undefined ? { options } : {}),
        ...(allowFreeform !== undefined ? { allowFreeform } : {}),
        ...(links !== undefined ? { links } : {}),
        ...(due !== undefined ? { due } : {}),
        ...(title !== undefined ? { title } : {}),
      };

      try {
        const outcome = await capabilities.humanAsker.ask(request);
        return outcome.ok ? textResult(describeRegistered(outcome)) : errorResult(outcome.message);
      } catch (cause) {
        return errorResult(
          `The inbox is unavailable (${cause instanceof Error ? cause.message : String(cause)}). `
          + 'Ask the person in your reply instead.',
        );
      }
    }
    case WITHDRAW_HUMAN_REQUEST_TOOL_NAME: {
      if (!capabilities.humanAsker) {
        return errorResult('The withdraw_human_request tool is not available in this conversation.');
      }
      const id = typeof args.id === 'string' ? args.id : '';
      try {
        const outcome = await capabilities.humanAsker.withdraw(id);
        return outcome.ok
          ? textResult(`Withdrew inbox item ${outcome.id}. The person will no longer see it as open.`)
          : errorResult(outcome.message);
      } catch (cause) {
        return errorResult(
          `The inbox is unavailable (${cause instanceof Error ? cause.message : String(cause)}); nothing changed.`,
        );
      }
    }
    case INBOX_STATUS_TOOL_NAME: {
      if (!capabilities.childInboxReader) {
        return errorResult('The inbox_status tool is not available in this conversation.');
      }
      const since = typeof args.since === 'number' ? args.since : undefined;
      try {
        const outcome = await capabilities.childInboxReader(since);
        return textResult(`${outcome.text}\ncursor: ${outcome.cursor}`);
      } catch (cause) {
        return errorResult(`The inbox is unavailable (${cause instanceof Error ? cause.message : String(cause)}).`);
      }
    }
    default:
      return errorResult(`Unknown tool: ${name}`);
  }
}
