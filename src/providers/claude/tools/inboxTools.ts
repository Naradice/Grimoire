import { tool } from '@anthropic-ai/claude-agent-sdk';
import { z } from 'zod';

import type {
  AskHumanArgs,
  AskHumanOutcome,
  ChildInboxReader,
  HumanAsker,
} from '../../../core/inbox/askHuman';

/**
 * The human inbox tools, offered to Claude on the plugin's own in-process
 * server (`grimoire`), beside `start_thread`. Definitions only: what they do is
 * behind the neutral `HumanAsker` and `ChildInboxReader` ports
 * (`docs/inbox-design.md` §4, §11).
 */
const SERVER = 'grimoire';
export const ASK_HUMAN_TOOL = `mcp__${SERVER}__ask_human`;
export const WITHDRAW_HUMAN_REQUEST_TOOL = `mcp__${SERVER}__withdraw_human_request`;
export const INBOX_STATUS_TOOL = `mcp__${SERVER}__inbox_status`;
export const CLARIFY_HUMAN_REQUEST_TOOL = `mcp__${SERVER}__clarify_human_request`;

type ToolResult = { content: { type: 'text'; text: string }[]; isError?: true };

function text(value: string): ToolResult {
  return { content: [{ type: 'text' as const, text: value }] };
}

function error(value: string): ToolResult {
  return { content: [{ type: 'text' as const, text: value }], isError: true };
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

export function askHumanTool(asker: HumanAsker) {
  return tool(
    'ask_human',
    'Register a question or task that only a person can answer, in the person\'s Grimoire inbox. '
    + 'Use it for a `decision` a person must make, or a `task` only a person can do (a login, a key, '
    + 'a purchase, a look at a screen). Do not use it to ask for information you can read from the vault. '
    + 'Mark the option you recommend with `recommended` when you have one. The call returns at once and does '
    + 'not wait: the answer arrives later in this conversation as a message, so write the question so it stands '
    + 'alone, with the material needed to decide in `detail` or `links`.',
    {
      kind: z.enum(['decision', 'task']).describe(
        '"decision": the person chooses an option or writes an answer. "task": the person does something and marks it done.',
      ),
      question: z.string().describe('What is being decided, or what the person must do. 1–300 characters, one line to read.'),
      detail: z.string().optional().describe('Why a person is needed and the material to decide on. Markdown, at most 2000 characters.'),
      options: z.array(z.object({
        label: z.string().describe('At most 80 characters.'),
        description: z.string().optional().describe('At most 300 characters.'),
        recommended: z.boolean().optional().describe('At most one option.'),
      })).optional().describe('Decision only: 2–6 choices. Leave out for a question answered in words only. Not allowed on a task.'),
      allowFreeform: z.boolean().optional().describe('Whether a written answer is accepted. Default true for a decision, false for a task.'),
      links: z.array(z.string()).optional().describe('Up to 8 vault-relative note paths, each optionally with #heading.'),
      due: z.string().optional().describe('YYYY-MM-DD, not in the past. Only when there is a real date.'),
      title: z.string().optional().describe('A short label for the inbox row. Defaults to the question.'),
    },
    async (args) => {
      const request: AskHumanArgs = {
        kind: args.kind,
        question: args.question,
        ...(args.detail !== undefined ? { detail: args.detail } : {}),
        ...(args.options !== undefined ? { options: args.options } : {}),
        ...(args.allowFreeform !== undefined ? { allowFreeform: args.allowFreeform } : {}),
        ...(args.links !== undefined ? { links: args.links } : {}),
        ...(args.due !== undefined ? { due: args.due } : {}),
        ...(args.title !== undefined ? { title: args.title } : {}),
      };
      try {
        const outcome = await asker.ask(request);
        return outcome.ok ? text(describeRegistered(outcome)) : error(outcome.message);
      } catch (cause) {
        // A refusal never throws into the model's turn (§4.4).
        return error(`The inbox is unavailable (${cause instanceof Error ? cause.message : String(cause)}). `
          + 'Ask the person in your reply instead.');
      }
    },
  );
}

export function withdrawHumanRequestTool(asker: HumanAsker) {
  return tool(
    'withdraw_human_request',
    'Withdraw an inbox item this conversation registered with ask_human and no longer needs answered. '
    + 'Works only while the item is still open; otherwise nothing changes.',
    {
      id: z.string().describe('The inbox item id ask_human returned.'),
    },
    async (args) => {
      try {
        const outcome = await asker.withdraw(args.id);
        return outcome.ok
          ? text(`Withdrew inbox item ${outcome.id}. The person will no longer see it as open.`)
          : error(outcome.message);
      } catch (cause) {
        return error(`The inbox is unavailable (${cause instanceof Error ? cause.message : String(cause)}); nothing changed.`);
      }
    },
  );
}

/**
 * The thread's answer to a question the person asked back about an open item
 * (`docs/inbox-design.md` §6.7). The description is short on purpose: every
 * thread with the inbox reads it on every turn.
 */
export function clarifyHumanRequestTool(asker: HumanAsker) {
  return tool(
    'clarify_human_request',
    'Answer a question the person asked about your open inbox item: the text is added to the item\'s '
    + 'explanation. The item stays open.',
    {
      id: z.string().describe('The inbox item id.'),
      detail: z.string().describe('Markdown, at most 2000 characters.'),
    },
    async (args) => {
      try {
        const outcome = await asker.clarify(args.id, args.detail);
        return outcome.ok
          ? text(`Added to inbox item ${outcome.id}. It is still open; the answer will arrive as before.`)
          : error(outcome.message);
      } catch (cause) {
        return error(`The inbox is unavailable (${cause instanceof Error ? cause.message : String(cause)}); nothing changed.`);
      }
    },
  );
}

export function inboxStatusTool(reader: ChildInboxReader) {
  return tool(
    'inbox_status',
    'Read what the threads you started asked a person through the inbox, and what the person answered, '
    + 'changed since your last call. Read-only: it marks nothing and delivers nothing. Pass back the cursor '
    + 'the previous call returned; without one you get everything unfinished plus what finished in the last 24 hours.',
    {
      since: z.union([z.string(), z.number()]).optional()
        .describe('The cursor the previous inbox_status call returned, exactly as given.'),
    },
    async (args) => {
      try {
        const outcome = await reader(args.since);
        return text(`${outcome.text}\ncursor: ${outcome.cursor}`);
      } catch (cause) {
        return error(`The inbox is unavailable (${cause instanceof Error ? cause.message : String(cause)}).`);
      }
    },
  );
}
