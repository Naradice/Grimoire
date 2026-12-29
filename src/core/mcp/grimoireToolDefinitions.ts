import type {
  AskHumanArgs,
  AskHumanOutcome,
  ChildInboxReader,
  HumanAsker,
} from '../inbox/askHuman';
import type { ThreadCloser } from '../threads/threadClose';
import type { ThreadSender } from '../threads/threadSend';
import type { ThreadSpawner } from '../threads/threadSpawn';

export const GRIMOIRE_TOOL_SERVER_NAME = 'grimoire';
export const START_THREAD_TOOL_NAME = 'start_thread';
export const LIST_THREAD_MODELS_TOOL_NAME = 'list_thread_models';
export const CLOSE_THREAD_TOOL_NAME = 'close_thread';
export const SEND_TO_THREAD_TOOL_NAME = 'send_to_thread';
export const ASK_HUMAN_TOOL_NAME = 'ask_human';
export const WITHDRAW_HUMAN_REQUEST_TOOL_NAME = 'withdraw_human_request';
export const CLARIFY_HUMAN_REQUEST_TOOL_NAME = 'clarify_human_request';
export const INBOX_STATUS_TOOL_NAME = 'inbox_status';

export interface GrimoireToolCapabilities {
  readonly threadSpawner?: ThreadSpawner;
  readonly threadCloser?: ThreadCloser;
  readonly threadSender?: ThreadSender;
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

export const CLARIFY_HUMAN_REQUEST_DEFINITION: McpToolDefinition = {
  name: CLARIFY_HUMAN_REQUEST_TOOL_NAME,
  description:
    "Answer a question the person asked about your open inbox item: the text is added to the item's "
    + 'explanation. The item stays open.',
  inputSchema: {
    type: 'object',
    properties: {
      id: {
        type: 'string',
        description: 'The inbox item id.',
      },
      detail: {
        type: 'string',
        description: 'Markdown, at most 2000 characters.',
      },
    },
    required: ['id', 'detail'],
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
        type: ['string', 'number'],
        description: 'The cursor the previous inbox_status call returned, exactly as given.',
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
      provider: {
        type: 'string',
        description:
          'Id of the provider to run the thread on, for example "codex". Leave out to use this '
          + 'thread\'s. Set it only when the person or your instructions name one.',
      },
      model: {
        type: 'string',
        description:
          'Model id of that provider. Leave out for the model a new chat starts with. An unknown '
          + 'provider or model is refused with the list of those available; list_thread_models shows it beforehand.',
      },
      reasoning: {
        type: 'string',
        description:
          'Reasoning level of the model, for example "high" or "xhigh". Claude and Codex only. '
          + 'Leave out for the default.',
      },
    },
    required: ['role', 'message'],
  },
};

export const LIST_THREAD_MODELS_DEFINITION: McpToolDefinition = {
  name: LIST_THREAD_MODELS_TOOL_NAME,
  description:
    'List the providers, models and reasoning levels start_thread accepts, with each plan\'s usage. '
    + 'Read it before naming one.',
  inputSchema: { type: 'object', properties: {} },
};

export const SEND_TO_THREAD_DEFINITION: McpToolDefinition = {
  name: SEND_TO_THREAD_TOOL_NAME,
  description:
    'Send a follow-up to a thread you started that has finished its turn, for example what a '
    + 'review found. It keeps its conversation. The call returns at once; you are told when it '
    + 'finishes. A thread that is working or closed is not written to.',
  inputSchema: {
    type: 'object',
    properties: {
      thread: {
        type: 'string',
        description: 'The id start_thread returned, or the thread title.',
      },
      message: {
        type: 'string',
        description: 'What to tell the thread.',
      },
    },
    required: ['thread', 'message'],
  },
};

export const CLOSE_THREAD_DEFINITION: McpToolDefinition = {
  name: CLOSE_THREAD_TOOL_NAME,
  description:
    'Close the tab of a thread you started that has finished. Its conversation is kept. '
    + 'A thread that is still working is not closed.',
  inputSchema: {
    type: 'object',
    properties: {
      thread: {
        type: 'string',
        description: 'The id start_thread returned, or the thread title.',
      },
    },
    required: ['thread'],
  },
};

/** Returns the tools currently available given the provided capabilities. */
export function getGrimoireToolDefinitions(capabilities: GrimoireToolCapabilities): McpToolDefinition[] {
  const tools: McpToolDefinition[] = [];
  if (capabilities.threadSpawner) {
    tools.push(START_THREAD_DEFINITION);
  }
  if (capabilities.threadSpawner?.listModels) {
    tools.push(LIST_THREAD_MODELS_DEFINITION);
  }
  if (capabilities.threadSender) {
    tools.push(SEND_TO_THREAD_DEFINITION);
  }
  if (capabilities.threadCloser) {
    tools.push(CLOSE_THREAD_DEFINITION);
  }
  if (capabilities.humanAsker) {
    tools.push(ASK_HUMAN_DEFINITION, WITHDRAW_HUMAN_REQUEST_DEFINITION, CLARIFY_HUMAN_REQUEST_DEFINITION);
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
      const provider = typeof args.provider === 'string' ? args.provider : undefined;
      const model = typeof args.model === 'string' ? args.model : undefined;
      const reasoning = typeof args.reasoning === 'string' ? args.reasoning : undefined;
      const outcome = await capabilities.threadSpawner({
        role,
        message,
        ...(title ? { title } : {}),
        ...(folder ? { folder } : {}),
        ...(provider ? { provider } : {}),
        ...(model ? { model } : {}),
        ...(reasoning ? { reasoning } : {}),
      });
      return outcome.ok
        ? textResult(`Started "${outcome.title}" as thread ${outcome.threadId}. It is working in its own tab.`
          + (outcome.warning ? ` ${outcome.warning}` : ''))
        : errorResult(outcome.message);
    }
    case LIST_THREAD_MODELS_TOOL_NAME: {
      const listModels = capabilities.threadSpawner?.listModels;
      return listModels
        ? textResult(await listModels())
        : errorResult('The list_thread_models tool is not available in this conversation.');
    }
    case SEND_TO_THREAD_TOOL_NAME: {
      if (!capabilities.threadSender) {
        return errorResult('The send_to_thread tool is not available in this conversation.');
      }
      const thread = typeof args.thread === 'string' ? args.thread : '';
      const message = typeof args.message === 'string' ? args.message : '';
      const outcome = await capabilities.threadSender({ thread, message });
      return outcome.ok
        ? textResult(`Sent to "${outcome.title}". It is working in its own tab.`
          + (outcome.warning ? ` ${outcome.warning}` : ''))
        : errorResult(outcome.message);
    }
    case CLOSE_THREAD_TOOL_NAME: {
      if (!capabilities.threadCloser) {
        return errorResult('The close_thread tool is not available in this conversation.');
      }
      const thread = typeof args.thread === 'string' ? args.thread : '';
      const outcome = await capabilities.threadCloser({ thread });
      if (!outcome.ok) {
        return errorResult(outcome.message);
      }
      const inbox = outcome.openInboxItems > 0
        ? ` It has ${outcome.openInboxItems} open inbox item(s); an answer reopens it.`
        : '';
      return textResult(`Closed "${outcome.title}".${inbox}`);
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
    case CLARIFY_HUMAN_REQUEST_TOOL_NAME: {
      if (!capabilities.humanAsker) {
        return errorResult('The clarify_human_request tool is not available in this conversation.');
      }
      const id = typeof args.id === 'string' ? args.id : '';
      const detail = typeof args.detail === 'string' ? args.detail : '';
      try {
        const outcome = await capabilities.humanAsker.clarify(id, detail);
        return outcome.ok
          ? textResult(`Added to inbox item ${outcome.id}. It is still open; the answer will arrive as before.`)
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
      const since = typeof args.since === 'number' || typeof args.since === 'string'
        ? args.since
        : undefined;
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
